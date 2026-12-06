// Java decode tap: a transparent TCP relay that decodes every Minecraft packet with the vanilla
// server's own protocol codecs (net.minecraft.network.protocol) and reports what fails to decode.
//
// --timeline FILE appends one line per decoded packet (conn, ms since start, flow, phase, type,
// toString summary single-lined, capped) so a run can be replayed in order; the report alone has
// only per-type counts.
// Usage: DecodeTap --listen HOST:PORT --target HOST:PORT --report FILE [--capture DIR] [--stdin-exit]
// --capture DIR writes the first 8 successfully decoded bodies of every packet type as hex lines to
// DIR/<flow>-<phase>-<type>.hex (the reference bytes for protocol round-trip tests).
//
// Relay: one reader thread per direction copies each chunk, queues the copy for decoding and only then
// writes the original bytes to the peer. Decoding runs on its own thread per connection, so it never
// delays or alters forwarding. A decode queue over its byte/chunk budget marks the connection
// undecodable; the relay keeps going.
//
// Decode mirrors Connection.configureSerialization (Connection):
//   Varint21FrameDecoder -> frame split: 1-3 byte length prefix; zero length or a 21-bit overflow is fatal
//                           for that direction, because frame boundaries are lost.
//   CompressionDecoder   -> per-frame zlib layer once a login compression packet set the threshold
//                           (validateDecompressed = true, as on the server).
//   PacketDecoder        -> ProtocolInfo.codec() (Mojang's codecs), then the leftover-bytes check.
// Protocol state follows the vanilla listeners: the handshake intention, login acknowledgement,
// configuration finish and acknowledgement, and start_configuration. Encryption is never used by the
// backends; an encryption request makes the connection undecodable from that point.
//
// Report JSON: {packets, errors, undecoded_chunks_at_exit, by_type:{"<dir> <phase> <type>":{packets,errors}},
//               samples:[first 200 errors]}.
// Written every 10 s and on exit (after every connection's decode queue has drained, so the report never
// silently omits a span); the final stdout line is "decode-tap: <packets> packets, <errors> errors".

import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import io.netty.buffer.ByteBuf;
import io.netty.buffer.Unpooled;
import io.netty.handler.codec.DecoderException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import java.util.zip.DataFormatException;
import java.util.zip.Inflater;
import net.minecraft.core.RegistryAccess;
import net.minecraft.network.ProtocolInfo;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.network.VarInt;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.configuration.ConfigurationProtocols;
import net.minecraft.network.protocol.configuration.ServerboundFinishConfigurationPacket;
import net.minecraft.network.protocol.game.ClientboundGameEventPacket;
import net.minecraft.network.protocol.game.ClientboundLoginPacket;
import net.minecraft.network.protocol.game.ClientboundRespawnPacket;
import net.minecraft.network.protocol.game.ClientboundStartConfigurationPacket;
import net.minecraft.network.protocol.game.GameProtocols;
import net.minecraft.network.protocol.game.ServerboundConfigurationAcknowledgedPacket;
import net.minecraft.network.protocol.handshake.ClientIntent;
import net.minecraft.network.protocol.handshake.ClientIntentionPacket;
import net.minecraft.network.protocol.handshake.HandshakeProtocols;
import net.minecraft.network.protocol.login.ClientboundHelloPacket;
import net.minecraft.network.protocol.login.ClientboundLoginCompressionPacket;
import net.minecraft.network.protocol.login.LoginProtocols;
import net.minecraft.network.protocol.login.ServerboundLoginAcknowledgedPacket;
import net.minecraft.network.protocol.status.StatusProtocols;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.level.GameType;

public final class DecodeTap {
   static final int QUEUE_CAPACITY = 1 << 16;
   static final long QUEUE_BYTE_BUDGET = 32L << 20;
   static final int HEAD_BYTES = 64;
   static final int MAX_SAMPLES = 200;
   static final int MAX_UNCOMPRESSED = 8388608;   // CompressionDecoder.MAXIMUM_UNCOMPRESSED_LENGTH
   static final int REPORT_SECONDS = 10;
   static final int CONNECT_TIMEOUT_MS = 5000;
   static final int SHUTDOWN_DRAIN_SECONDS = 2;

   static final Report REPORT = new Report();
   static final Object REPORT_LOCK = new Object();
   static final AtomicInteger CONN_IDS = new AtomicInteger();
   static final Gson GSON = new GsonBuilder().setPrettyPrinting().disableHtmlEscaping().create();

   // Live connections, so shutdown() can drain every decode queue before the final report.
   // Registration is ordered against the shutdown snapshot by CONNS_LOCK.
   static final Set<Conn> CONNS = ConcurrentHashMap.newKeySet();
   static final Object CONNS_LOCK = new Object();
   static final AtomicLong UNDECODED_AT_EXIT = new AtomicLong();

   // Set once by init() before the listener opens; read-only afterwards.
   static RegistryAccess ACCESS;
   static ProtocolInfo<?> S2C_PLAY;
   static final Map<String, Map<Integer, String>> NAMES = new HashMap<>();

   static Path reportPath;
   /** `--capture DIR`: null when off. Each type's first CAPTURE_PER_TYPE good bodies go to DIR/<flow>-<phase>-<type>.hex. */
   static Path capturePath;
   static final int CAPTURE_PER_TYPE = 8;
   static final Map<String, Integer> CAPTURED = new HashMap<>();
   static volatile ServerSocket server;
   static volatile boolean shuttingDown;
   static ScheduledExecutorService timer;
   /** `--timeline FILE`: one line per decoded packet, appended as it decodes. Null when off. */
   static Path timelinePath;
   static final Object TIMELINE_LOCK = new Object();
   /** One line per packet: `conn dir epochMillis phase type summary`, so it lines up with the driver's clock. */
   static void timeline(Conn conn, String flow, Phase phase, String type, Packet<?> packet) {
      if (timelinePath == null) {
         return;
      }
      String summary = String.valueOf(packet).replaceAll("\\s+", " ");
      if (summary.length() > 400) {
         summary = summary.substring(0, 400);
      }
      String line = conn.id + " " + flow + " " + System.currentTimeMillis() + " "
         + phaseName(phase) + " " + type + " " + summary + "\n";
      synchronized (TIMELINE_LOCK) {
         try {
            Files.writeString(timelinePath, line, StandardOpenOption.CREATE, StandardOpenOption.APPEND);
         } catch (Exception e) {
            System.err.println("decode-tap: timeline write failed: " + e);
         }
      }
   }

   /** Appends one successfully decoded packet body (packet id included) as a hex line to its type's capture file. */
   static synchronized void capture(String flow, Phase phase, String type, byte[] body) {
      String key = flow + "-" + phaseName(phase) + "-" + type.replace(':', '_').replace('/', '_');
      int n = CAPTURED.getOrDefault(key, 0);
      if (n >= CAPTURE_PER_TYPE) {
         return;
      }
      CAPTURED.put(key, n + 1);
      try {
         Files.createDirectories(capturePath);
         Files.writeString(capturePath.resolve(key + ".hex"), HexFormat.of().formatHex(body) + "\n",
            java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND);
      } catch (Exception e) {
         System.err.println("decode-tap: capture write failed: " + e);
      }
   }

   enum Phase { HANDSHAKE, STATUS, LOGIN, CONFIGURATION, PLAY }

   record Chunk(Stream stream, byte[] bytes) {}

   public static void main(String[] args) throws Exception {
      String listen = null;
      String target = null;
      String report = null;
      boolean stdinExit = false;
      for (int i = 0; i < args.length; i++) {
         switch (args[i]) {
            case "--listen" -> listen = args[++i];
            case "--target" -> target = args[++i];
            case "--report" -> report = args[++i];
            case "--capture" -> capturePath = Path.of(args[++i]).toAbsolutePath();
            case "--timeline" -> timelinePath = Path.of(args[++i]).toAbsolutePath();
            case "--stdin-exit" -> stdinExit = true;
            default -> throw new IllegalArgumentException("unknown argument: " + args[i]);
         }
      }
      if (listen == null || target == null || report == null) {
         System.err.println("usage: DecodeTap --listen HOST:PORT --target HOST:PORT --report FILE [--capture DIR] [--timeline FILE] [--stdin-exit]");
         System.exit(2);
      }
      InetSocketAddress listenAddr = address(listen);
      InetSocketAddress targetAddr = address(target);
      reportPath = Path.of(report).toAbsolutePath();

      Runtime.getRuntime().addShutdownHook(daemon("tap-shutdown", DecodeTap::shutdown));
      init(); // bootstrap the vanilla registries before any connection needs them

      timer = Executors.newSingleThreadScheduledExecutor(r -> daemon("tap-report", r));
      timer.scheduleAtFixedRate(DecodeTap::writeReport, REPORT_SECONDS, REPORT_SECONDS, TimeUnit.SECONDS);

      if (stdinExit) {
         daemon("tap-stdin", () -> {
            try {
               while (System.in.read() >= 0) {
                  // drain until the orchestrator closes our stdin
               }
            } catch (IOException ignored) {
               // treat a broken stdin like EOF
            }
            System.exit(0);
         }).start();
      }

      server = new ServerSocket();
      server.setReuseAddress(true);
      server.bind(listenAddr);
      Bootstrap.realStdoutPrintln("decode-tap: listening " + listenAddr + " -> " + targetAddr + ", report " + reportPath);
      try {
         while (true) {
            Socket client = server.accept();
            Socket upstream = new Socket();
            try {
               client.setTcpNoDelay(true);
               upstream.setTcpNoDelay(true);
               upstream.connect(targetAddr, CONNECT_TIMEOUT_MS);
            } catch (IOException e) {
               System.err.println("decode-tap: connect to " + targetAddr + " failed: " + e);
               closeQuietly(client);
               closeQuietly(upstream);
               continue;
            }
            new Conn(CONN_IDS.incrementAndGet(), client, upstream).start();
         }
      } catch (IOException e) {
         if (!shuttingDown) {
            throw e;
         }
      }
   }

   static InetSocketAddress address(String hostPort) {
      int colon = hostPort.lastIndexOf(':');
      if (colon <= 0) {
         throw new IllegalArgumentException("expected HOST:PORT, got " + hostPort);
      }
      return new InetSocketAddress(hostPort.substring(0, colon), Integer.parseInt(hostPort.substring(colon + 1)));
   }

   /** Bootstraps the vanilla registries and captures the protocol objects this tap decodes with. */
   static void init() {
      ACCESS = VanillaBootstrap.load().compositeAccess();
      S2C_PLAY = GameProtocols.CLIENTBOUND_TEMPLATE.bind(RegistryFriendlyByteBuf.decorator(ACCESS));
      name("c2s", Phase.HANDSHAKE, HandshakeProtocols.SERVERBOUND_TEMPLATE);
      name("c2s", Phase.STATUS, StatusProtocols.SERVERBOUND_TEMPLATE);
      name("c2s", Phase.LOGIN, LoginProtocols.SERVERBOUND_TEMPLATE);
      name("c2s", Phase.CONFIGURATION, ConfigurationProtocols.SERVERBOUND_TEMPLATE);
      name("c2s", Phase.PLAY, GameProtocols.SERVERBOUND_TEMPLATE);
      name("s2c", Phase.STATUS, StatusProtocols.CLIENTBOUND_TEMPLATE);
      name("s2c", Phase.LOGIN, LoginProtocols.CLIENTBOUND_TEMPLATE);
      name("s2c", Phase.CONFIGURATION, ConfigurationProtocols.CLIENTBOUND_TEMPLATE);
      name("s2c", Phase.PLAY, GameProtocols.CLIENTBOUND_TEMPLATE);
   }

   static void name(String flow, Phase phase, ProtocolInfo.DetailsProvider template) {
      Map<Integer, String> ids = new HashMap<>();
      template.details().listPackets((type, id) -> ids.put(id, type.id().toString()));
      NAMES.put(flow + "/" + phaseName(phase), ids);
   }

   static String phaseName(Phase phase) {
      return phase.name().toLowerCase(Locale.ROOT);
   }

   static String typeName(String flow, Phase phase, int packetId) {
      if (packetId < 0) {
         return "?";
      }
      Map<Integer, String> ids = NAMES.get(flow + "/" + phaseName(phase));
      if (ids == null) {
         return "unknown#" + packetId;
      }
      return ids.getOrDefault(packetId, "unknown#" + packetId);
   }

   static Thread daemon(String name, Runnable task) {
      Thread t = new Thread(task, name);
      t.setDaemon(true);
      return t;
   }

   static void closeQuietly(Socket s) {
      try {
         s.close();
      } catch (IOException ignored) {
         // already closed
      }
   }

   static void closeQuietly(ServerSocket s) {
      try {
         s.close();
      } catch (IOException ignored) {
         // already closed
      }
   }

   static void shutdown() {
      Conn[] conns;
      synchronized (CONNS_LOCK) {
         // Refuse connections registering from here on, and snapshot the ones to drain.
         shuttingDown = true;
         conns = CONNS.toArray(new Conn[0]);
      }
      closeQuietly(server);
      if (timer != null) {
         timer.shutdownNow();
      }
      // Close every relay so the pumps make their last offer, then let the decode queues drain: the final
      // report must account for every forwarded byte (decoded, or an error naming the unverified span).
      for (Conn c : conns) {
         closeQuietly(c.client);
         closeQuietly(c.upstream);
      }
      long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(SHUTDOWN_DRAIN_SECONDS);
      for (Conn c : conns) {
         if (!c.awaitQuiesce(deadline)) {
            int left = c.queue.size();
            UNDECODED_AT_EXIT.addAndGet(left);
            Chunk first = c.queue.peek();
            recordError(c, first == null ? "both" : first.stream().flow,
               first == null ? c.s2c.phase : first.stream().phase, -1, -1, Unpooled.EMPTY_BUFFER, 0,
               "undecoded chunks at exit: " + left + " (connection not settled, forwarded traffic past this point is unverified)");
         }
      }
      JsonObject snapshot = writeReport();
      Bootstrap.realStdoutPrintln("decode-tap: " + snapshot.get("packets").getAsLong() + " packets, " + snapshot.get("errors").getAsLong() + " errors");
   }

   /** Writes the report atomically and returns the snapshot it wrote. */
   static JsonObject writeReport() {
      synchronized (REPORT_LOCK) {
         JsonObject snapshot = REPORT.toJson();
         try {
            Files.createDirectories(reportPath.getParent());
            Path tmp = reportPath.resolveSibling(reportPath.getFileName() + ".tmp");
            Files.writeString(tmp, GSON.toJson(snapshot) + "\n");
            Files.move(tmp, reportPath, StandardCopyOption.REPLACE_EXISTING);
         } catch (Exception e) {
            System.err.println("decode-tap: report write failed: " + e);
         }
         return snapshot;
      }
   }

   static void recordError(Conn conn, String flow, Phase phase, int packetId, int wire, ByteBuf buf, int mark, String error) {
      int n = Math.max(0, Math.min(HEAD_BYTES, buf.writerIndex() - mark));
      byte[] head = new byte[n];
      buf.getBytes(mark, head);
      String type = typeName(flow, phase, packetId);
      JsonObject sample = new JsonObject();
      sample.addProperty("conn", conn.id);
      sample.addProperty("dir", flow);
      sample.addProperty("phase", phaseName(phase));
      sample.addProperty("packet_id", packetId);
      sample.addProperty("type", type);
      sample.addProperty("len", wire);
      sample.addProperty("head_hex", HexFormat.of().formatHex(head));
      sample.addProperty("error", error);
      REPORT.error(flow + " " + phaseName(phase) + " " + type, sample);
   }

   /** Report counters and the first MAX_SAMPLES errors; every method is synchronized on this object. */
   static final class Report {
      private long packets;
      private long errors;
      private final TreeMap<String, long[]> byType = new TreeMap<>();
      private final JsonArray samples = new JsonArray();

      synchronized void ok(String key) {
         packets++;
         counts(key)[0]++;
      }

      synchronized void error(String key, JsonObject sample) {
         errors++;
         counts(key)[1]++;
         if (samples.size() < MAX_SAMPLES) {
            samples.add(sample);
         }
      }

      private long[] counts(String key) {
         return byType.computeIfAbsent(key, k -> new long[2]);
      }

      synchronized JsonObject toJson() {
         JsonObject root = new JsonObject();
         root.addProperty("packets", packets);
         root.addProperty("errors", errors);
         root.addProperty("undecoded_chunks_at_exit", UNDECODED_AT_EXIT.get());
         JsonObject types = new JsonObject();
         for (Map.Entry<String, long[]> e : byType.entrySet()) {
            JsonObject c = new JsonObject();
            c.addProperty("packets", e.getValue()[0]);
            c.addProperty("errors", e.getValue()[1]);
            types.add(e.getKey(), c);
         }
         root.add("by_type", types);
         root.add("samples", samples.deepCopy());
         return root;
      }
   }

   /** One client connection: two socket pumps, one decode thread, and both decoder directions. */
   static final class Conn {
      final int id;
      final Socket client;
      final Socket upstream;
      final BlockingQueue<Chunk> queue = new ArrayBlockingQueue<>(QUEUE_CAPACITY);
      /** Queued chunk bytes; bounds the queue by memory before the chunk-count valve can fill it. */
      final AtomicLong queuedBytes = new AtomicLong();
      final AtomicBoolean overflowed = new AtomicBoolean();
      /** Live pump threads (2); each decrements after its last possible offer, so no teardown tail is dropped. */
      final AtomicInteger livePumps = new AtomicInteger(2);
      /** Counted down when the decode thread has consumed every chunk both pumps offered. */
      final CountDownLatch quiesced = new CountDownLatch(1);
      final ProtocolInfo<?>[] c2sInfo = new ProtocolInfo<?>[Phase.values().length];
      final ProtocolInfo<?>[] s2cInfo = new ProtocolInfo<?>[Phase.values().length];
      final Stream c2s;
      final Stream s2c;
      // Decode thread only: compression threshold (-1 = off) and the GameProtocols.Context gamemode flag.
      int threshold = -1;
      final TapContext context = new TapContext();

      Conn(int id, Socket client, Socket upstream) {
         this.id = id;
         this.client = client;
         this.upstream = upstream;
         this.c2s = new Stream(this, true);
         this.s2c = new Stream(this, false);
         c2sInfo[Phase.HANDSHAKE.ordinal()] = HandshakeProtocols.SERVERBOUND;
         c2sInfo[Phase.STATUS.ordinal()] = StatusProtocols.SERVERBOUND;
         c2sInfo[Phase.LOGIN.ordinal()] = LoginProtocols.SERVERBOUND;
         c2sInfo[Phase.CONFIGURATION.ordinal()] = ConfigurationProtocols.SERVERBOUND;
         // The server binds serverbound play with itself as the context: hasInfiniteMaterials() is creative
         // mode, canUseCommandBlocks() the gamemaster-block permission (see TapContext).
         c2sInfo[Phase.PLAY.ordinal()] = GameProtocols.SERVERBOUND_TEMPLATE.bind(RegistryFriendlyByteBuf.decorator(ACCESS), context);
         s2cInfo[Phase.STATUS.ordinal()] = StatusProtocols.CLIENTBOUND;
         s2cInfo[Phase.LOGIN.ordinal()] = LoginProtocols.CLIENTBOUND;
         s2cInfo[Phase.CONFIGURATION.ordinal()] = ConfigurationProtocols.CLIENTBOUND;
         s2cInfo[Phase.PLAY.ordinal()] = S2C_PLAY;
      }

      void start() {
         synchronized (CONNS_LOCK) {
            if (shuttingDown) {
               // The final report is already being assembled: refuse instead of relaying unverified bytes.
               closeQuietly(client);
               closeQuietly(upstream);
               return;
            }
            CONNS.add(this);
         }
         daemon("tap-decode-" + id, this::decodeLoop).start();
         daemon("tap-c2s-" + id, () -> pump(client, upstream, c2s)).start();
         daemon("tap-s2c-" + id, () -> pump(upstream, client, s2c)).start();
      }

      void pump(Socket from, Socket to, Stream stream) {
         byte[] buf = new byte[65536];
         try (InputStream in = from.getInputStream(); OutputStream out = to.getOutputStream()) {
            int n;
            while ((n = in.read(buf)) >= 0) {
               if (n > 0) {
                  // Queue the copy before writing, so decode order follows causal order across both directions.
                  offer(stream, buf, n);
                  out.write(buf, 0, n);
                  out.flush();
               }
            }
         } catch (IOException e) {
            // peer closed or reset: fall through and close both sides
         } finally {
            closeQuietly(client);
            closeQuietly(upstream);
            // After the last possible offer, so decodeLoop cannot drop a connection teardown tail.
            livePumps.decrementAndGet();
         }
      }

      /** Queues one chunk for decoding. Over budget the connection is undecodable, but relaying continues. */
      void offer(Stream stream, byte[] buf, int n) {
         if (overflowed.get()) {
            return;
         }
         long total = queuedBytes.addAndGet(n);
         if (total > QUEUE_BYTE_BUDGET || !queue.offer(new Chunk(stream, Arrays.copyOf(buf, n)))) {
            queuedBytes.addAndGet(-n);
            if (overflowed.compareAndSet(false, true)) {
               recordError(this, stream.flow, stream.phase, -1, n, Unpooled.EMPTY_BUFFER, 0,
                  "decode queue overflow (" + QUEUE_BYTE_BUDGET + " bytes or " + QUEUE_CAPACITY
                     + " chunks): connection undecodable from here");
            }
         }
      }

      void decodeLoop() {
         try {
            while (true) {
               Chunk chunk = queue.poll(100, TimeUnit.MILLISECONDS);
               if (chunk == null) {
                  if (livePumps.get() == 0) {
                     // Both pumps made their last offer before this read, so nothing can arrive behind us.
                     Chunk rest;
                     while ((rest = queue.poll()) != null) {
                        consume(rest);
                     }
                     return;
                  }
                  continue;
               }
               consume(chunk);
            }
         } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
         } catch (Throwable t) {
            // Last-ditch: never let the decode thread die without leaving evidence in the report.
            recordError(this, "both", s2c.phase, -1, -1, Unpooled.EMPTY_BUFFER, 0,
               "decode thread died, connection undecodable from here: " + t);
         } finally {
            c2s.inflater.end();
            s2c.inflater.end();
            CONNS.remove(this);
            quiesced.countDown();
         }
      }

      void consume(Chunk chunk) {
         queuedBytes.addAndGet(-chunk.bytes().length);
         if (overflowed.get()) {
            return;
         }
         try {
            chunk.stream().feed(chunk.bytes());
         } catch (Throwable t) {
            // A decoder crash must never silently stop decoding the rest of the connection.
            recordError(this, chunk.stream().flow, chunk.stream().phase, -1, -1, Unpooled.EMPTY_BUFFER, 0,
               "decoder crashed, connection undecodable from here: " + t);
            chunk.stream().stopped = true;
         }
      }

      /** Waits (bounded) until both pumps finished and the decode queue drained; false if not settled. */
      boolean awaitQuiesce(long deadlineNanos) {
         long leftMs = TimeUnit.NANOSECONDS.toMillis(deadlineNanos - System.nanoTime());
         try {
            quiesced.await(Math.max(0, leftMs), TimeUnit.MILLISECONDS);
         } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
         }
         return quiesced.getCount() == 0 && queue.isEmpty();
      }
   }

   /**
    * One direction of one connection. The decode thread owns it, but {@link #phase} is read by the pump
    * threads and shutdown() for overflow/exit error evidence, hence volatile.
    */
   static final class Stream {
      final Conn conn;
      final boolean serverbound;
      final String flow;
      final ByteBuf pending = Unpooled.buffer(16384);
      final Inflater inflater = new Inflater();
      volatile Phase phase = Phase.HANDSHAKE;
      boolean stopped;

      Stream(Conn conn, boolean serverbound) {
         this.conn = conn;
         this.serverbound = serverbound;
         this.flow = serverbound ? "c2s" : "s2c";
      }

      void feed(byte[] chunk) {
         if (stopped) {
            return;
         }
         pending.writeBytes(chunk);
         while (!stopped && splitFrame()) {
            // keep splitting while complete frames remain
         }
         pending.discardReadBytes();
      }

      /** Varint21FrameDecoder mirror. Returns false when more bytes are needed or the stream stopped. */
      boolean splitFrame() {
         int start = pending.readerIndex();
         int end = pending.writerIndex();
         int length = 0;
         int header = 0;
         while (true) {
            if (start + header >= end) {
               return false;
            }
            int b = pending.getByte(start + header) & 0xff;
            length |= (b & 0x7f) << (7 * header);
            header++;
            if ((b & 0x80) == 0) {
               break;
            }
            if (header == 3) {
               fatal("length wider than 21-bit");
               return false;
            }
         }
         if (length == 0) {
            fatal("Frame length cannot be zero");
            return false;
         }
         if (end - (start + header) < length) {
            return false;
         }
         pending.skipBytes(header);
         ByteBuf frame = pending.readSlice(length);
         onFrame(frame);
         return true;
      }

      void fatal(String error) {
         recordError(conn, flow, phase, -1, -1, pending, pending.readerIndex(), error + ": direction stopped");
         stopped = true;
      }

      /** CompressionDecoder mirror, then PacketDecoder. */
      void onFrame(ByteBuf frame) {
         int wire = frame.readableBytes();
         ByteBuf body = frame;
         if (conn.threshold >= 0) {
            int mark = frame.readerIndex();
            try {
               int uncompressed = VarInt.read(frame);
               if (uncompressed != 0) {
                  if (uncompressed < conn.threshold) {
                     throw new DecoderException("Badly compressed packet - size of " + uncompressed
                        + " is below server threshold of " + conn.threshold);
                  }
                  if (uncompressed > MAX_UNCOMPRESSED) {
                     throw new DecoderException("Badly compressed packet - size of " + uncompressed
                        + " is larger than protocol maximum of " + MAX_UNCOMPRESSED);
                  }
                  body = Unpooled.wrappedBuffer(inflate(frame, uncompressed));
               }
            } catch (Exception e) {
               fail(-1, wire, frame, mark, e);
               return;
            }
         }
         decodePacket(wire, body);
      }

      byte[] inflate(ByteBuf frame, int uncompressed) throws DataFormatException {
         byte[] input = new byte[frame.readableBytes()];
         frame.readBytes(input);
         inflater.reset();
         inflater.setInput(input);
         byte[] out = new byte[uncompressed];
         int produced = 0;
         while (produced < uncompressed) {
            int r = inflater.inflate(out, produced, uncompressed - produced);
            if (r == 0) {
               break;
            }
            produced += r;
         }
         if (produced != uncompressed) {
            throw new DecoderException("Badly compressed packet - actual length of uncompressed payload " + produced
               + " is does not match declared size " + uncompressed);
         }
         return out;
      }

      /** PacketDecoder mirror: codec decode, leftover-bytes check, then protocol-state transitions. */
      void decodePacket(int wire, ByteBuf body) {
         int mark = body.readerIndex();
         int packetId;
         try {
            packetId = VarInt.read(body);
         } catch (Exception e) {
            fail(-1, wire, body, mark, e);
            return;
         }
         body.readerIndex(mark);
         byte[] raw = null;
         if (capturePath != null) {
            raw = new byte[body.readableBytes()];
            body.getBytes(mark, raw);
         }
         ProtocolInfo<?> info = (serverbound ? conn.c2sInfo : conn.s2cInfo)[phase.ordinal()];
         if (info == null) {
            fail(packetId, wire, body, mark, new IllegalStateException("no " + flow + " protocol in phase " + phaseName(phase)));
            return;
         }
         Packet<?> packet;
         try {
            packet = info.codec().decode(body);
         } catch (Exception e) {
            fail(packetId, wire, body, mark, e);
            return;
         }
         String type = typeName(flow, phase, packetId);
         if (body.isReadable()) {
            fail(packetId, wire, body, mark, new IllegalStateException("Packet " + packetId + "/" + type + " was larger than expected, found "
               + body.readableBytes() + " bytes extra"));
         } else {
            REPORT.ok(flow + " " + phaseName(phase) + " " + type);
            if (raw != null) {
               capture(flow, phase, type, raw);
            }
            timeline(conn, flow, phase, type, packet);
         }
         transition(packet);
      }

      void fail(int packetId, int wire, ByteBuf buf, int mark, Exception e) {
         recordError(conn, flow, phase, packetId, wire, buf, mark, e.getClass().getSimpleName() + ": " + e.getMessage());
      }

      /** Mirrors the vanilla listeners' protocol switches. Each switch is applied where the server applies it. */
      void transition(Packet<?> packet) {
         if (serverbound) {
            switch (phase) {
               case HANDSHAKE -> {
                  if (packet instanceof ClientIntentionPacket intention) {
                     // server/network/ServerHandshakePacketListenerImpl; TRANSFER uses login.
                     Phase next = intention.intention() == ClientIntent.STATUS ? Phase.STATUS : Phase.LOGIN;
                     phase = next;
                     conn.s2c.phase = next;
                  }
               }
               case LOGIN -> {
                  if (packet instanceof ServerboundLoginAcknowledgedPacket) {
                     // ServerLoginPacketListenerImpl handleLoginAcknowledgement switches both directions.
                     phase = Phase.CONFIGURATION;
                     conn.s2c.phase = Phase.CONFIGURATION;
                  }
               }
               case CONFIGURATION -> {
                  if (packet instanceof ServerboundFinishConfigurationPacket) {
                     // ServerConfigurationPacketListenerImpl switches both directions.
                     phase = Phase.PLAY;
                     conn.s2c.phase = Phase.PLAY;
                  }
               }
               case PLAY -> {
                  if (packet instanceof ServerboundConfigurationAcknowledgedPacket) {
                     // ServerGamePacketListenerImpl.
                     phase = Phase.CONFIGURATION;
                  }
               }
               default -> {
               }
            }
            return;
         }
         if (packet instanceof ClientboundLoginCompressionPacket compression) {
            // Sets the threshold for both directions (ServerLoginPacketListenerImpl).
            conn.threshold = compression.getCompressionThreshold();
         } else if (packet instanceof ClientboundHelloPacket) {
            // Encryption request: the backends are offline, so this should never happen.
            recordError(conn, "s2c", phase, -1, -1, Unpooled.EMPTY_BUFFER, 0,
               "encryption request: connection undecodable from here");
            conn.c2s.stopped = true;
            conn.s2c.stopped = true;
         } else if (packet instanceof ClientboundLoginPacket login) {
            conn.context.creative = login.commonPlayerSpawnInfo().gameType() == GameType.CREATIVE;
         } else if (packet instanceof ClientboundRespawnPacket respawn) {
            conn.context.creative = respawn.commonPlayerSpawnInfo().gameType() == GameType.CREATIVE;
         } else if (packet instanceof ClientboundGameEventPacket gameEvent
            && gameEvent.getEvent() == ClientboundGameEventPacket.CHANGE_GAME_MODE) {
            // ServerPlayer.setGameMode (ServerPlayer) switches the
            // gamemode context mid-session with no Login/Respawn packet: the param is the new GameType id.
            conn.context.creative = (int) gameEvent.getParam() == GameType.CREATIVE.getId();
         } else if (packet instanceof ClientboundStartConfigurationPacket) {
            // ServerGamePacketListenerImpl switches outbound right after sending.
            phase = Phase.CONFIGURATION;
         }
      }
   }
}

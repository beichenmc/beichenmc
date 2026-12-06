// dialog_capture.js — capture RAW `show_dialog` packets from the vanilla
// oracle for `/dialog show <player> <inline SNBT dialog>`.
//
// Usage: node dialog_capture.js <host> <port> <rconPort> <rconPass>
// Writes tools/bots/captures/dialog-<host>-<port>.json:
//   { meta, cases: [{ name, snbt, packetHex, payloadHex }], decodeErrors }
//
// `payloadHex` strips the packet-id varint and the `Holder` varint (0 =
// inline), i.e. exactly the NBT `NbtIo.writeAnyTag` bytes the Rust
// `mc_protocol::dialog` model must reproduce.
const net = require('net');
const fs = require('fs');
const path = require('path');
const mc = require('minecraft-protocol');

const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25590);
const rconPort = Number(process.argv[4] || 25591);
const rconPass = process.argv[5] || 'oracle';

const H = require('./lib/harness');
const USER = 'DlgCap';

// Every case exercises one codec path the Rust port emits (see
// crates/protocol/src/dialog.rs). SNBT is the vanilla inline form
// (`ResourceOrIdArgument` accepts it), so the oracle runs the exact same
// codecs the plugin's dialogs go through.
const CASES = [
  { name: 'notice_min', snbt: '{type:"minecraft:notice",title:"Hola"}' },
  {
    name: 'notice_body_inputs',
    snbt: '{type:"minecraft:notice",title:"Hola",can_close_with_escape:false,pause:false,after_action:"none",body:{type:"minecraft:plain_message",contents:"cuerpo",width:180},inputs:[{key:"a",type:"minecraft:boolean",label:"L",initial:true},{key:"b",type:"minecraft:text",label:"T",initial:"x",max_length:40},{key:"c",type:"minecraft:single_option",options:[{id:"on",display:"ON",initial:true},{id:"off",display:"OFF"}],label:"O",label_visible:false},{key:"d",type:"minecraft:number_range",label:"N",label_format:"options.generic_value",start:5.0,end:3600.0,initial:30.0,step:5.0}]}',
  },
  {
    name: 'multi_action_grid',
    snbt: '{type:"minecraft:multi_action",title:"M",after_action:"none",pause:false,actions:[{label:"A",tooltip:"tt",width:130,action:{type:"minecraft:dynamic/custom",id:"beichen:ui/x/0"}},{label:"B",width:80,action:{type:"minecraft:dynamic/custom",id:"beichen:ui/x/1",additions:{k:1}}},{label:"",width:1,action:{type:"minecraft:dynamic/custom",id:"beichen:ui/x/2"}}],columns:3}',
  },
  {
    name: 'confirmation',
    snbt: '{type:"minecraft:confirmation",title:"C",yes:{label:"Si",width:120,action:{type:"minecraft:run_command",command:"/say hola"}},no:{label:"No",width:120}}',
  },
  {
    name: 'server_links_builtin',
    snbt: '{type:"minecraft:server_links",title:"L",columns:1,button_width:310}',
  },
  {
    name: 'dialog_list_tag',
    snbt: '{type:"minecraft:dialog_list",title:"D",dialogs:"#minecraft:quick_actions",columns:2,button_width:150}',
  },
  {
    name: 'single_option_short_form',
    snbt: '{type:"minecraft:notice",title:"SO",inputs:[{key:"c",type:"minecraft:single_option",options:["on"],label:"O"}]}',
  },
  {
    name: 'item_body',
    snbt: '{type:"minecraft:notice",title:"I",body:{type:"minecraft:item",item:{id:"minecraft:paper",count:2},description:{type:"minecraft:plain_message",contents:"d"}}}',
  },
  {
    name: 'static_actions',
    snbt: '{type:"minecraft:multi_action",title:"S",actions:[{label:"u",action:{type:"minecraft:open_url",url:"https://example.invalid"}},{label:"c",action:{type:"minecraft:custom",id:"beichen:test",payload:{a:1b}}},{label:"d",action:{type:"minecraft:dynamic/run_command",template:"/say $(a)"}}]}',
  },
];

function varintLen(buf) {
  // returns the byte length of the leading VarInt
  let i = 0;
  for (;;) {
    if (i >= buf.length) return i;
    const b = buf[i];
    i++;
    if ((b & 0x80) === 0) return i;
  }
}

function stripHolderPrefix(hex) {
  const buf = Buffer.from(hex, 'hex');
  const idLen = varintLen(buf);
  const rest = buf.subarray(idLen);
  const holderLen = varintLen(rest);
  return rest.subarray(holderLen).toString('hex');
}

const client = mc.createClient({ host, port, username: USER, version: '26.1', auth: 'offline' });
let decodeErrors = [];
try {
  H.attachDecodeGuard(client, USER);
  decodeErrors = H.getDecodeErrors();
} catch (_) {
  /* best-effort */
}

let lastShowDialog = null;
client.on('packet', (data, meta, buffer) => {
  if (meta && meta.name === 'show_dialog' && buffer) {
    lastShowDialog = buffer.toString('hex');
  }
});

client.on('error', (e) => {
  console.log('client error:', e.message);
});

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

// The oracle does not send `player_position` to a client that never acks
// `player_loaded`; the play-state `login` packet is the reliable "we are in
// the world" signal (it carries our entity id).
client.once('login', async () => {
  console.log('in play; settling...');
  await sleep(3000);
  const rc = H.rconClient(host, rconPort, rconPass);
  const out = [];
  for (const c of CASES) {
    const cmd = `dialog show ${USER} ${c.snbt}`;
    lastShowDialog = null;
    await rc.cmd(cmd);
    await sleep(700);
    const hex = lastShowDialog;
    if (!hex) {
      console.log(`!! no show_dialog for ${c.name}`);
      out.push({ name: c.name, snbt: c.snbt, packetHex: null, payloadHex: null });
      continue;
    }
    const payloadHex = stripHolderPrefix(hex);
    console.log(`${c.name}: packet ${hex.length / 2}B, nbt ${payloadHex.length / 2}B`);
    out.push({ name: c.name, snbt: c.snbt, packetHex: hex, payloadHex });
  }
  const outDir = path.join(__dirname, 'captures');
  fs.mkdirSync(outDir, { recursive: true });
  const outFile = path.join(outDir, `dialog-${host}-${port}.json`);
  fs.writeFileSync(
    outFile,
    JSON.stringify(
      {
        meta: { host, port, capturedAt: new Date().toISOString(), version: '26.1' },
        cases: out,
        decodeErrors: decodeErrors.map(String),
      },
      null,
      1,
    ),
  );
  console.log('wrote', outFile, '| cases:', out.length);
  await rc.cmd(`dialog clear ${USER}`).catch(() => {});
  try {
    client.end();
  } catch {}
  setTimeout(() => process.exit(0), 300);
});

setTimeout(() => {
  console.log('global timeout');
  process.exit(1);
}, 120000);

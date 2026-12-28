# Optional Bedrock access with official GeyserMC

Choose **one** route. The normal `./beichenmc --standalone` Java Edition server runs its own gateway and backend without a JVM. It does not start Geyser. Neither Blood executable loads Java plugins. Supply and maintain Java and the official JARs yourself; none are bundled or downloaded by the launchers.

## Java accounts: run Geyser Standalone alongside BeichenMC

Use this route if each Bedrock player can sign in with a Java Edition account. Geyser Standalone is a **separate Java application**, not a plugin. Its Java connection goes to the same authenticated listener as ordinary Java clients.

1. Follow [server setup](PROXY_SETUP.md) and [EULA and local data requirements](EULA_COMPLIANCE.md). Start `./beichenmc --standalone` with online mode enabled. The default public Java port is TCP `25565`. Never aim Geyser at the private backend on `25566`.
2. Install Java 21 or newer. Follow the [official Geyser Standalone setup](https://geysermc.org/wiki/geyser/setup) to put `Geyser-Standalone.jar` in a dedicated directory, for example `./geyser`. If you need a new config, run the JAR directly once in that directory with the listener firewalled, then stop it. Keep an existing operator config instead of regenerating it.
3. Edit the corresponding sections of `geyser/config.yml`. For the default gateway on the same host:

   ```yaml
   bedrock:
     port: 19132
     transport: nethernet
   java:
     address: 127.0.0.1
     port: 25565
     auth-type: online
   ```

4. From the release directory, launch the add-on in a separate terminal or service:

   ```sh
   ./beichenmc-geyser --work-dir ./geyser
   ```

   Use `--java /path/to/java` to select a runtime instead of `java` on `PATH`. Relative paths start at the caller's directory. Install Python 3 with PyYAML for the launcher's input checks. On Linux the launcher selects the first executable of `/usr/bin/python3` and `/usr/local/bin/python3`; on Windows it checks standard Python installation directories. It runs Python in isolated mode (`-I`), without searching `PATH` for Python.

   Both files must be readable regular files, not symlinks or reparse points. The launcher checks the `PK 03 04` ZIP header on `Geyser-Standalone.jar` and uses `yaml.safe_load` to require a nonempty UTF-8 YAML mapping in `config.yml`. These checks do not authenticate the JAR or validate individual Geyser settings. If a check fails, the launcher stops before starting Java and leaves the files unchanged. On success it runs `java -jar Geyser-Standalone.jar` in the supplied directory. Geyser manages authentication and its runtime files; the launcher does not supervise the server.

## Bedrock accounts: install Geyser and Floodgate on existing Velocity

Use this route for players without Java Edition accounts. **Velocity replaces the bundled gateway** here. Do not start `beichenmc-geyser`, `--standalone` or `--proxy` in this topology.

1. Follow [Geyser's Velocity setup](https://geysermc.org/wiki/geyser/setup) and [Floodgate's proxy setup](https://geysermc.org/wiki/floodgate/setup/). Put the official Velocity builds of Geyser and Floodgate in **Velocity's** `plugins/` directory. Restart Velocity to generate their configs, then stop it before editing.
2. In `plugins/Geyser-Velocity/config.yml`, configure the Bedrock listener as above and set `java.auth-type` to `floodgate` instead of `online`. Let the plugin connect internally to Velocity. Keep Floodgate's `key.pem` private on Velocity. Do not install either plugin or copy that key to the Blood backend.
3. Keep `online-mode = true` for Java clients in `velocity.toml`. Set `player-info-forwarding-mode = "modern"` and `forwarding-secret-file = "forwarding.secret"`. Route the desired `[servers]` entry directly to `127.0.0.1:25566` and include it in `try` if it is the default destination. Use a private forwarding file readable only by the service account, **not** the Floodgate key.
4. With Velocity in `./velocity` and the [prepared backend data](EULA_COMPLIANCE.md) in `./run`, start the backend from the release directory, then restart Velocity:

   ```sh
   ./beichenmc --backend --work-dir ./run --vanilla-data ./run/vanilla-data \
     --bind 127.0.0.1 --port 25566 --online-mode true \
     --forwarding modern --velocity-secret-file ./velocity/forwarding.secret
   ```

Floodgate verifies Bedrock identities on the trusted Java proxy. The backend relies on Velocity's signed Modern forwarding, not a Floodgate API or a client claim. Never grant privileges based on a name or prefix. Use the authenticated UUID and never switch to offline mode to work around a rejected login.

## Network and compatibility

For NetherNet, reserve the Geyser port (default `19132`) for **both TCP and UDP** and forward both for public access. Keep the backend and RCON private. See [Geyser setup](https://geysermc.org/wiki/geyser/setup) for signaling and client support. Before opening access, check that your versions accept the Java client version Geyser emulates, reject direct backend joins, and preserve authenticated UUIDs and permissions across reconnects. A running JVM alone does not establish login or gameplay compatibility.

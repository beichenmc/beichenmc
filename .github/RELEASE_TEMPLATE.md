# BeichenMC `vX.Y.Z`

Minecraft: Java Edition 26.4

## What's new

- Plain-English summary of user-visible fix or improvement 1.
- Plain-English summary of user-visible fix or improvement 2.

## Downloads

Pick your OS at **[beichen.uhce.top/downloads](https://beichen.uhce.top/downloads)**, or grab a file directly below:

| Platform | Server (most users) | Optional Edge Proxy (Java 1.20–26.4 + Bedrock) |
|---|---|---|
| **Linux (x86_64, standard)** | `beichenmc-vX.Y.Z-linux-x86_64-v3` | `beichenmc-proxy-vX.Y.Z-linux-x86_64-v3` |
| **Windows (64-bit)** | `beichenmc-vX.Y.Z-windows-x86_64.exe` | `beichenmc-proxy-vX.Y.Z-windows-x86_64.exe` |
| **Linux ARM64 (Ampere / Pi / Graviton)** | `beichenmc-vX.Y.Z-linux-aarch64` | `beichenmc-proxy-vX.Y.Z-linux-aarch64` |

*(Advanced builds for AVX-512 CPUs `x86_64-v4`, the offline `beichen-plugin-compile` tool, `.debug` symbols, and `SHA256SUMS.txt` are also attached below.)*

## Quick start

```sh
# First time only (extracts official 26.4 tables into ./vanilla-data/ under the Minecraft EULA):
./beichenmc --extract --accept-eula

# Start the server:
./beichenmc nogui
```

<details>
<summary>Technical changelog & verification details</summary>

- Detailed Rust / crate-level notes here.
- Verify checksums with `sha256sum -c --ignore-missing SHA256SUMS.txt`.

</details>

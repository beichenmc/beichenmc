# `beichen-plugin-fmt`

Zero-dependency Minecraft 1.21.5+ / 26.4 JSON text-component serializer for [BeichenMC](https://beichen.uhce.top/) WebAssembly (`wasm32-wasip2`) guest plugins and pure-Rust Minecraft tooling.

- **Website:** [beichen.uhce.top](https://beichen.uhce.top/)
- **Documentation:** [beichen.uhce.top/docs](https://beichen.uhce.top/docs) · [docs.rs/beichen-plugin-fmt](https://docs.rs/beichen-plugin-fmt)
- **Plugin Ecosystem:** [beichen.uhce.top/plugins](https://beichen.uhce.top/plugins)
- **Benchmarks & Tech Report:** [beichen.uhce.top/tech](https://beichen.uhce.top/tech)
- **Repository:** [github.com/beichenmc/beichenmc](https://github.com/beichenmc/beichenmc)

## Features

- **Zero external dependencies** — pure Rust `std`, ideal for small `.wasm` guest binaries.
- **Legacy `&` / `§` formatting (`legacy_to_json`, `lines_to_json`)** — supports standard 16 colors (`&0`–`&f`), decorations (`&k`/`&l`/`&m`/`&n`/`&o`/`&r`), 24-bit hex (`&#RRGGBB`, `§#RRGGBB`, `&x&r&r&g&g&b&b`), and preserves unknown `&X` sequences verbatim.
- **MiniMessage tags (`minimessage_to_json`)** — supports named colors, `<#RRGGBB>`, `<color:...>`, nested style stacks, negated decorations (`<!italic>`, `<italic:false>`), `<reset>`, `<newline>`/`<br>`, multi-stop `<gradient:...>`, `<rainbow>`, backslash escapes, literal preservation of unknown tags, and Minecraft 1.21.5+ / 26.4 snake_case `click_event` & `hover_event`.
- **Player input sanitization (`user_text`)** — strips `§` and control characters, neutralizes `&` before template splicing, and caps character length cleanly.

## Usage

```toml
[dependencies]
beichen-plugin-fmt = "0.4"
```

```rust
use beichen_plugin_fmt::{legacy_to_json, minimessage_to_json, user_text};

let welcome = legacy_to_json("&#31B0E6Welcome &fplayer!");
assert!(welcome.contains("\"color\":\"#31b0e6\""));

let button = minimessage_to_json(
    "<gold><bold><click:open_url:'https://beichen.uhce.top/'>BeichenMC</click></bold></gold>",
);
assert!(button.contains("\"click_event\""));

let safe = legacy_to_json(&format!("&7Reason: {}", user_text("&c&lspoof", 64)));
assert!(!safe.contains("\"bold\":true"));
```

## Interoperability Notice

`beichen-plugin-fmt` is an independent MIT-licensed Rust implementation of legacy Minecraft formatting codes, MiniMessage-style markup syntax, and Minecraft JSON text components for BeichenMC plugins. BeichenMC is an unofficial open-source project; not an official Minecraft product, and not approved by or associated with Mojang or Microsoft.

## License

Licensed under the [MIT License](LICENSE).

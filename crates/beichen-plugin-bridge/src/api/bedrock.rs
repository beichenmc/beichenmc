//! Host implementation for the additive `beichenmc:bedrock@0.1.0` WIT interface.
//!
//! Exposes native Bedrock session metadata (`is-bedrock`, `device-os`, `input-mode`,
//! `xuid`, `get-player-info`) to WASM guest plugins without touching the frozen `0.14.0` WIT.

use beichen_net::BedrockSessionMeta;
use beichen_plugin_host::bedrock::beichenmc::bedrock::host as bedrock_wit;
use beichen_plugin_host::bedrock::beichenmc::bedrock::types::{
    BedrockDeviceOs as DeviceOs, BedrockInputMode as InputMode, BedrockPlayerInfo,
    Host as BedrockTypesHost,
};

use super::ApiR;
use crate::ctx::ServerCtx;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Map Bedrock wire `DeviceOS` integer (from Login `clientData`) to WIT [`DeviceOs`].
pub fn device_os_from_wire(code: i32) -> DeviceOs {
    match code {
        1 => DeviceOs::Android,
        2 => DeviceOs::Ios,
        3 => DeviceOs::Osx,
        4 => DeviceOs::FireOs,
        5 => DeviceOs::GearVr,
        6 => DeviceOs::Hololens,
        7 => DeviceOs::Win10,
        8 => DeviceOs::Win32,
        9 => DeviceOs::Dedicated,
        10 => DeviceOs::Tvos,
        11 => DeviceOs::Playstation,
        12 => DeviceOs::NintendoSwitch,
        13 => DeviceOs::Xbox,
        14 => DeviceOs::WindowsPhone,
        15 => DeviceOs::Linux,
        _ => DeviceOs::Unknown,
    }
}

/// Map Bedrock wire `CurrentInputMode` integer to WIT [`InputMode`].
pub fn input_mode_from_wire(code: i32) -> InputMode {
    match code {
        1 => InputMode::MouseKeyboard,
        2 => InputMode::Touch,
        3 => InputMode::Gamepad,
        4 => InputMode::MotionController,
        _ => InputMode::Unknown,
    }
}

/// Convert [`BedrockSessionMeta`] into the flat WIT [`BedrockPlayerInfo`] record.
pub fn session_meta_to_wit(meta: &BedrockSessionMeta) -> BedrockPlayerInfo {
    BedrockPlayerInfo {
        xuid: meta.xuid.clone(),
        device_os: device_os_from_wire(meta.device_os),
        input_mode: input_mode_from_wire(meta.input_mode),
        protocol_version: meta.bedrock_protocol,
        skin_id: meta.skin_id.clone(),
    }
}

impl<'a> ApiR<'a> {
    /// Returns `true` when `player` is online and connected over the native Bedrock protocol.
    pub fn is_bedrock_player(&self, player: &str) -> bool {
        self.online_player(player)
            .is_some_and(|p| p.conn.is_bedrock())
    }

    /// Returns the native [`BedrockSessionMeta`] for `player`, or `None` for Java/offline players.
    pub fn bedrock_session_meta(&self, player: &str) -> Option<&'a BedrockSessionMeta> {
        self.online_player(player)?.conn.bedrock_meta()
    }
}

impl BedrockTypesHost for ServerCtx {}

impl bedrock_wit::Host for ServerCtx {
    fn is_bedrock(&mut self, player: String) -> R<bool> {
        let api = self.api()?;
        Ok(api.r().is_bedrock_player(&player))
    }

    fn device_os(&mut self, player: String) -> R<Option<DeviceOs>> {
        let api = self.api()?;
        Ok(api
            .r()
            .bedrock_session_meta(&player)
            .map(|m| device_os_from_wire(m.device_os)))
    }

    fn input_mode(&mut self, player: String) -> R<Option<InputMode>> {
        let api = self.api()?;
        Ok(api
            .r()
            .bedrock_session_meta(&player)
            .map(|m| input_mode_from_wire(m.input_mode)))
    }

    fn xuid(&mut self, player: String) -> R<Option<String>> {
        let api = self.api()?;
        Ok(api
            .r()
            .bedrock_session_meta(&player)
            .map(|m| m.xuid.clone()))
    }

    fn get_player_info(&mut self, player: String) -> R<Option<BedrockPlayerInfo>> {
        let api = self.api()?;
        Ok(api
            .r()
            .bedrock_session_meta(&player)
            .map(session_meta_to_wit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_os_and_input_mode_wire_mappings_cover_all_platforms() {
        assert_eq!(device_os_from_wire(1), DeviceOs::Android);
        assert_eq!(device_os_from_wire(2), DeviceOs::Ios);
        assert_eq!(device_os_from_wire(7), DeviceOs::Win10);
        assert_eq!(device_os_from_wire(11), DeviceOs::Playstation);
        assert_eq!(device_os_from_wire(12), DeviceOs::NintendoSwitch);
        assert_eq!(device_os_from_wire(13), DeviceOs::Xbox);
        assert_eq!(device_os_from_wire(15), DeviceOs::Linux);
        assert_eq!(device_os_from_wire(99), DeviceOs::Unknown);

        assert_eq!(input_mode_from_wire(1), InputMode::MouseKeyboard);
        assert_eq!(input_mode_from_wire(2), InputMode::Touch);
        assert_eq!(input_mode_from_wire(3), InputMode::Gamepad);
        assert_eq!(input_mode_from_wire(4), InputMode::MotionController);
        assert_eq!(input_mode_from_wire(0), InputMode::Unknown);
    }

    #[test]
    fn session_meta_converts_cleanly_to_wit_record() {
        let meta = BedrockSessionMeta {
            xuid: "2535400000123456".to_string(),
            device_os: 7,
            input_mode: 1,
            bedrock_protocol: 2225,
            skin_id: "Standard_Custom".to_string(),
        };
        let info = session_meta_to_wit(&meta);
        assert_eq!(info.xuid, "2535400000123456");
        assert_eq!(info.device_os, DeviceOs::Win10);
        assert_eq!(info.input_mode, InputMode::MouseKeyboard);
        assert_eq!(info.protocol_version, 2225);
        assert_eq!(info.skin_id, "Standard_Custom");
    }

    #[test]
    fn java_and_bedrock_conn_handles_report_expected_metadata() {
        let (tx_j, _rx_j) = tokio::sync::mpsc::unbounded_channel();
        let java_conn = beichen_net::ConnHandle {
            id: 1,
            tx: tx_j.clone(),
            addr: "127.0.0.1:12345".parse().unwrap(),
            compression: std::sync::atomic::AtomicI32::new(-1),
            closed: std::sync::atomic::AtomicBool::new(false),
            terminal: std::sync::atomic::AtomicBool::new(false),
            recv_play: std::sync::atomic::AtomicU64::new(0),
            uuid: Default::default(),
            name: Default::default(),
            out: beichen_net::OutBatch::new(tx_j),
            protocol: beichen_net::ClientProtocol::Java777,
            sink: false,
        };
        assert!(!java_conn.is_bedrock());
        assert!(java_conn.bedrock_meta().is_none());

        let (tx_b, _rx_b) = tokio::sync::mpsc::unbounded_channel();
        let meta = BedrockSessionMeta {
            xuid: "2535400000654321".to_string(),
            device_os: 1,
            input_mode: 2,
            bedrock_protocol: 2225,
            skin_id: "MobileSkin".to_string(),
        };
        let bedrock_conn = beichen_net::ConnHandle::new_bedrock(
            2,
            tx_b,
            "127.0.0.1:19132".parse().unwrap(),
            meta,
        );
        assert!(bedrock_conn.is_bedrock());
        let got = session_meta_to_wit(bedrock_conn.bedrock_meta().expect("bedrock meta"));
        assert_eq!(got.xuid, "2535400000654321");
        assert_eq!(got.device_os, DeviceOs::Android);
        assert_eq!(got.input_mode, InputMode::Touch);
        assert_eq!(got.protocol_version, 2225);
    }
}

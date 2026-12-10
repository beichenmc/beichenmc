//! `egress` interface — outbound network side effects: fire-and-forget
//! HTTP POSTs and batched `http-deliver` requests, both on the per-plugin
//! `minreq` worker (`plugins/http_worker.rs`) — no subprocess, private
//! destinations refused unless the manifest allows them (S12/S13).

use bytes::Bytes;

use super::super::ctx::PluginState;
use super::super::ctx::{ServerCtx, uuid_by_any};
use super::super::http_worker::{
    AllowEntry, HTTP_POST_TIMEOUT_SECS, HttpEgress, HttpOutcome, bound_batch, check_url,
    parse_allow_entry,
};
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Cap on one egress body (webhook payloads are small).
const HTTP_MAX_BODY: usize = 512 * 1024;

impl Api<'_> {
    /// `egress.http-post` — fire-and-forget on this plugin's
    /// [`HttpEgress`] worker (S12: the old curl subprocess is gone — a
    /// guest URL could smuggle `-K<path>` config options past
    /// `Command::arg`, turning one host file write into arbitrary file
    /// write; `minreq` takes no argv).
    pub fn http_post(&mut self, url: &str, body: &str, content_type: &str) {
        self.shared.http_post(self.plugin, url, body, content_type);
    }

    /// `egress.send-plugin-message` — clientbound `custom_payload` (play),
    /// e.g. "bungeecord:main" to talk to Velocity through the player's
    /// connection.
    pub fn send_plugin_message(&mut self, player: uuid::Uuid, channel: &str, data: &[u8]) {
        let Ok(channel) = channel.parse::<mc_protocol::Identifier>() else {
            tracing::warn!("[{}] plugin api: bad channel {channel:?}", self.plugin);
            return;
        };
        self.send_to(
            player,
            mc_data::packets::play::clientbound::CUSTOM_PAYLOAD,
            &mc_protocol::packets::play_clientbound_ui::CustomPayload {
                channel,
                payload: Bytes::copy_from_slice(data),
            },
        );
    }
}

// ---------------------------------------------------------------------------
// `egress.http-deliver` / `egress.take-http-outcomes`
// ---------------------------------------------------------------------------

impl PluginState {
    /// This plugin's parsed `[egress] allow-hosts`, cached after first parse so
    /// repeated `http-post`/`http-deliver` calls do not re-parse CIDR/hostname lists.
    fn egress_entries(&mut self, plugin: &str) -> &[AllowEntry] {
        let allow = &self.egress_allow;
        self.egress_allow_parsed.get_or_insert_with(|| {
            allow
                .iter()
                .filter_map(|e| parse_allow_entry(e, plugin))
                .collect()
        })
    }

    /// `egress.http-post` — fire-and-forget POST on this plugin's
    /// [`HttpEgress`] worker. The body cap, scheme check and allow-hosts
    /// policy are the same door `http_deliver` enforces; a refused call
    /// warns and drops (the contract has no outcome channel).
    pub fn http_post(&mut self, plugin: &str, url: &str, body: &str, content_type: &str) {
        if body.len() > HTTP_MAX_BODY {
            tracing::warn!("[{plugin}] http-post body too large ({} B), dropped", body.len());
            return;
        }
        let check_res = check_url(url, self.egress_entries(plugin));
        if let Err(e) = check_res {
            tracing::warn!("[{plugin}] http-post {url}: {e}");
            return;
        }
        let allow_for_start = if self.http.is_none() {
            Some(self.egress_entries(plugin).to_vec())
        } else {
            None
        };
        let accepted = self
            .http
            .get_or_insert_with(|| HttpEgress::start(plugin, allow_for_start.unwrap_or_default()))
            .post(crate::http_worker::HttpRequest {
                method: "POST".to_string(),
                url: url.to_string(),
                headers: vec![("Content-Type".to_string(), content_type.to_string())],
                body: Some(body.to_string()),
                timeout_secs: HTTP_POST_TIMEOUT_SECS,
            });
        if !accepted {
            tracing::warn!("[{plugin}] http-post {url}: delivery queue is full, dropped");
        }
    }

    /// `egress.http-deliver` — queue `requests` on this plugin's
    /// [`HttpEgress`] worker under `retry`. `Err` is the contract refusal:
    /// `"no requests"`, `"url must be http or https"` (checked before
    /// anything is queued), or `"delivery queue is full"`. `Ok` is the tag
    /// the one outcome will carry — queued, not delivered.
    ///
    /// The worker starts on the plugin's first accepted delivery and lives
    /// until the plugin's state drops; a refused call keeps it too, so a
    /// guest that fixes its URLs needs no second thread.
    pub fn http_deliver(
        &mut self,
        plugin: &str,
        mut requests: Vec<crate::http_worker::HttpRequest>,
        mut retry: crate::http_worker::HttpRetry,
    ) -> Result<u64, String> {
        bound_batch(&mut requests, &mut retry)?;
        {
            let allow = self.egress_entries(plugin);
            for req in &requests {
                check_url(&req.url, allow)?;
            }
        }
        let allow_for_start = if self.http.is_none() {
            Some(self.egress_entries(plugin).to_vec())
        } else {
            None
        };
        self.http
            .get_or_insert_with(|| HttpEgress::start(plugin, allow_for_start.unwrap_or_default()))
            .deliver(requests, retry)
    }

    /// `egress.take-http-outcomes` — this plugin's finished deliveries,
    /// each exactly once; empty when the plugin never delivered.
    pub fn take_http_outcomes(&mut self) -> Vec<HttpOutcome> {
        match self.http.as_ref() {
            Some(egress) => egress.drain(),
            None => Vec::new(),
        }
    }
}

impl wit::egress::Host for ServerCtx {
    fn http_post(&mut self, url: String, body: String, content_type: String) -> R<()> {
        let mut api = self.api()?;
        api.http_post(&url, &body, &content_type);
        Ok(())
    }

    fn send_plugin_message(
        &mut self,
        player: wt::PlayerId,
        channel: String,
        data: Vec<u8>,
    ) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_plugin_message(uuid, &channel, &data);
        Ok(())
    }

    /// `egress.http-deliver` — the batch queued on this plugin's own
    /// egress worker. State-only (the transport needs no `Server`), so it
    /// also runs in the `on-disable` window.
    fn http_deliver(
        &mut self,
        requests: Vec<wit::egress::HttpRequest>,
        retry: wit::egress::HttpRetry,
    ) -> R<Result<u64, String>> {
        let requests = requests
            .into_iter()
            .map(|r| crate::http_worker::HttpRequest {
                method: r.method,
                url: r.url,
                headers: r.headers.into_iter().map(|h| (h.name, h.value)).collect(),
                body: r.body,
                timeout_secs: r.timeout_secs,
            })
            .collect();
        let retry = crate::http_worker::HttpRetry {
            max_attempts: retry.max_attempts,
            on_rate_limit: retry.on_rate_limit,
            on_server_error: retry.on_server_error,
            backoff_ms: retry.backoff_ms,
            max_retry_wait_ms: retry.max_retry_wait_ms,
            max_total_wait_ms: retry.max_total_wait_ms,
        };
        Ok(self.state.http_deliver(&self.plugin, requests, retry))
    }

    /// This plugin's finished deliveries, each exactly once.
    fn take_http_outcomes(&mut self) -> R<Vec<wit::egress::HttpOutcome>> {
        Ok(self
            .state
            .take_http_outcomes()
            .into_iter()
            .map(|o| wit::egress::HttpOutcome {
                tag: o.tag,
                completed: o.completed,
                attempts: o.attempts,
                status: o.status,
                rate_limited: o.rate_limited,
                transport_error: o.transport_error,
                headers: o
                    .headers
                    .into_iter()
                    .map(|(name, value)| wit::egress::HttpHeader { name, value })
                    .collect(),
                body: o.body,
            })
            .collect())
    }
}


impl beichen_plugin_host::udp::beichenmc::udp::udp::Host for ServerCtx {
    fn bind(&mut self, bind_addr: String) -> R<Result<(u64, String), String>> {
        let udp = self.state.udp.get_or_insert_with(Default::default);
        Ok(udp.bind(&self.plugin, &bind_addr, &self.state.udp_allow))
    }

    fn close(&mut self, handle: u64) -> R<()> {
        if let Some(udp) = self.state.udp.as_mut() {
            udp.close(handle);
        }
        Ok(())
    }

    fn recv_batch(
        &mut self,
        handle: u64,
        max_count: u32,
    ) -> R<Vec<beichen_plugin_host::udp::beichenmc::udp::udp::Datagram>> {
        let Some(udp) = self.state.udp.as_ref() else {
            return Ok(Vec::new());
        };
        Ok(udp
            .recv_batch(handle, max_count)
            .into_iter()
            .map(|d| beichen_plugin_host::udp::beichenmc::udp::udp::Datagram {
                peer: d.peer,
                data: d.data,
            })
            .collect())
    }

    fn send_batch(
        &mut self,
        handle: u64,
        datagrams: Vec<beichen_plugin_host::udp::beichenmc::udp::udp::Datagram>,
    ) -> R<u32> {
        let Some(udp) = self.state.udp.as_ref() else {
            return Ok(0);
        };
        let converted = datagrams
            .into_iter()
            .map(|d| crate::udp_worker::UdpDatagram {
                peer: d.peer,
                data: d.data,
            })
            .collect();
        Ok(udp.send_batch(handle, converted))
    }
}

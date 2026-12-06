//! Production `minreq` HTTPS transport implementing [`beichen_state::replay::ReplayUploader`].

#![forbid(unsafe_code)]

use beichen_state::replay::ReplayUploader;

/// `minreq`-backed replay uploader injected into `ServerReplayState::uploader` at boot.
pub struct MinreqReplayUploader;

fn valid_upload_url(url: &str) -> Result<(), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("replay upload url must be http or https".to_string());
    }
    if url.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace()) {
        return Err("replay upload url contains invalid characters".to_string());
    }
    Ok(())
}

impl ReplayUploader for MinreqReplayUploader {
    fn head_exists(&self, url: &str, secret: &str, timeout_secs: u64) -> bool {
        if valid_upload_url(url).is_err() {
            return false;
        }
        let mut req = minreq::head(url)
            .with_timeout(timeout_secs)
            .with_follow_redirects(false);
        if !secret.is_empty() {
            req = req.with_header("X-Poll-Secret", secret);
        }
        req.send().map(|r| r.status_code == 200).unwrap_or(false)
    }

    fn post_bytes(
        &self,
        url: &str,
        secret: &str,
        timeout_secs: u64,
        body: Vec<u8>,
    ) -> Result<u16, String> {
        valid_upload_url(url)?;
        let mut req = minreq::post(url)
            .with_timeout(timeout_secs)
            .with_follow_redirects(false)
            .with_header("Content-Type", "application/octet-stream")
            .with_body(body);
        if !secret.is_empty() {
            req = req.with_header("X-Poll-Secret", secret);
        }
        req.send()
            .map(|r| r.status_code as u16)
            .map_err(|e| e.to_string())
    }

    fn post_empty(&self, url: &str, secret: &str, timeout_secs: u64) -> Result<u16, String> {
        valid_upload_url(url)?;
        let mut req = minreq::post(url)
            .with_timeout(timeout_secs)
            .with_follow_redirects(false);
        if !secret.is_empty() {
            req = req.with_header("X-Poll-Secret", secret);
        }
        req.send()
            .map(|r| r.status_code as u16)
            .map_err(|e| e.to_string())
    }
}

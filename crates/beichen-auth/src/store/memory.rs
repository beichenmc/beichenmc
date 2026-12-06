//! In-memory store for tests and ephemeral proxy instances.

use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::config::AuthSchema;
use crate::store::{offline_uuid, AuthAccount};

pub struct MemoryStore {
    accounts: Mutex<FxHashMap<String, AuthAccount>>,
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryStore {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(FxHashMap::default()),
        }
    }

    pub fn get_by_name(&self, username: &str) -> Option<AuthAccount> {
        self.accounts
            .lock()
            .get(&username.to_ascii_lowercase())
            .cloned()
    }

    pub fn get_by_premium_uuid(&self, mojang_uuid: Uuid) -> Option<AuthAccount> {
        self.accounts
            .lock()
            .values()
            .find(|a| a.is_premium && a.premium_uuid == Some(mojang_uuid))
            .cloned()
    }

    pub fn count_registrations_by_ip(&self, ip: &str) -> usize {
        self.accounts
            .lock()
            .values()
            .filter(|a| a.reg_ip == ip)
            .count()
    }

    pub fn list_accounts_by_ip(&self, ip: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .accounts
            .lock()
            .values()
            .filter(|a| a.reg_ip == ip || a.login_ip.as_deref() == Some(ip))
            .map(|a| a.nickname.clone())
            .collect();
        names.sort();
        names
    }

    pub fn upsert(&self, acc: &AuthAccount) {
        self.accounts
            .lock()
            .insert(acc.lowercase_nickname.clone(), acc.clone());
    }

    pub fn upsert_premium(
        &self,
        nickname: &str,
        mojang_uuid: Uuid,
        ip: &str,
        now_ms: i64,
        floodgate: bool,
    ) {
        let lower = nickname.to_ascii_lowercase();
        let mut map = self.accounts.lock();
        if let Some(existing) = map.get_mut(&lower) {
            existing.nickname = nickname.to_owned();
            existing.is_premium = true;
            existing.uuid = mojang_uuid;
            existing.premium_uuid = Some(mojang_uuid);
            existing.login_ip = Some(ip.to_owned());
            existing.login_date = Some(now_ms);
            existing.is_logged = true;
            existing.has_session = true;
            existing.floodgate = floodgate;
        } else {
            map.insert(
                lower.clone(),
                AuthAccount {
                    nickname: nickname.to_owned(),
                    lowercase_nickname: lower,
                    hash: String::new(),
                    is_premium: true,
                    uuid: mojang_uuid,
                    premium_uuid: Some(mojang_uuid),
                    floodgate,
                    reg_ip: ip.to_owned(),
                    reg_date: now_ms,
                    login_ip: Some(ip.to_owned()),
                    login_date: Some(now_ms),
                    has_session: true,
                    is_logged: true,
                    totp_secret: None,
                    email: None,
                    source_schema: AuthSchema::Limboauth,
                },
            );
        }
    }

    pub fn update_login_session(
        &self,
        lowercase_name: &str,
        ip: Option<&str>,
        login_date: Option<i64>,
        is_logged: bool,
        has_session: bool,
    ) {
        if let Some(acc) = self.accounts.lock().get_mut(lowercase_name) {
            acc.login_ip = ip.map(ToOwned::to_owned);
            acc.login_date = login_date;
            acc.is_logged = is_logged;
            acc.has_session = has_session;
        }
    }

    pub fn update_password(&self, lowercase_name: &str, new_hash: &str) {
        if let Some(acc) = self.accounts.lock().get_mut(lowercase_name) {
            acc.hash = new_hash.to_owned();
        }
    }

    pub fn update_totp(&self, lowercase_name: &str, secret: Option<&str>) {
        if let Some(acc) = self.accounts.lock().get_mut(lowercase_name) {
            acc.totp_secret = secret.map(ToOwned::to_owned);
        }
    }

    pub fn update_email(&self, lowercase_name: &str, email: Option<&str>) {
        if let Some(acc) = self.accounts.lock().get_mut(lowercase_name) {
            acc.email = email.map(ToOwned::to_owned);
        }
    }

    pub fn set_premium_status(
        &self,
        lowercase_name: &str,
        nickname: &str,
        mojang_uuid: Option<Uuid>,
        cracked_hash_if_clearing: Option<&str>,
    ) {
        if let Some(acc) = self.accounts.lock().get_mut(lowercase_name) {
            match mojang_uuid {
                Some(u) => {
                    acc.is_premium = true;
                    acc.premium_uuid = Some(u);
                    acc.uuid = u;
                    acc.hash.clear();
                }
                None => {
                    acc.is_premium = false;
                    acc.premium_uuid = None;
                    acc.uuid = offline_uuid(nickname);
                    acc.has_session = false;
                    acc.is_logged = false;
                    acc.login_ip = None;
                    acc.login_date = None;
                    if let Some(h) = cracked_hash_if_clearing.filter(|s| !s.is_empty()) {
                        acc.hash = h.to_owned();
                    } else if acc.hash.is_empty() {
                        acc.hash = "!".to_owned();
                    }
                }
            }
        }
    }

    pub fn rename_account(&self, old_lower: &str, new_nickname: &str, mojang_uuid: Uuid, ip: &str) {
        let mut map = self.accounts.lock();
        if let Some(mut acc) = map.remove(old_lower) {
            let new_lower = new_nickname.to_ascii_lowercase();
            acc.nickname = new_nickname.to_owned();
            acc.lowercase_nickname = new_lower.clone();
            acc.uuid = mojang_uuid;
            acc.premium_uuid = Some(mojang_uuid);
            acc.login_ip = Some(ip.to_owned());
            map.insert(new_lower, acc);
        }
    }

    pub fn delete_account(&self, lowercase_name: &str) -> bool {
        self.accounts.lock().remove(lowercase_name).is_some()
    }

    pub fn list_all(&self) -> Vec<AuthAccount> {
        self.accounts.lock().values().cloned().collect()
    }
}

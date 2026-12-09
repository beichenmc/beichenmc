//! Generic, versioned C-ABI contract (`ABI_VERSION = 1`) between BeichenMC's
//! tick thread and optional external native runtime addons (`.so` / `.dll`).
//!
//! # Safety & Ownership Rules
//! - Neither side ever frees memory allocated by the other across the FFI
//!   boundary: responses are written synchronously into a caller-provided
//!   [`WriteBytesFn`] callback before the FFI function returns.
//! - Every [`AddonVtable`] callback runs synchronously on BeichenMC's tick
//!   thread. The [`HostHandle`] passed into a callback is valid ONLY for the
//!   duration of that callback invocation and must never be retained or used
//!   from another thread.
//! - Addons must export `#[unsafe(no_mangle)] pub unsafe extern "C" fn beichen_native_addon_init(
//!     host: HostHandle,
//!     config_ptr: *const u8,
//!     config_len: usize,
//!     out_vtable: *mut AddonVtable,
//! ) -> i32`, returning `0` on success.

pub mod protocol;

use core::ffi::c_void;

pub use protocol::*;

/// Current ABI version. Hosts refuse addons whose `AddonVtable::abi_version`
/// does not equal this constant.
pub const ABI_VERSION: u32 = 1;

/// Symbol name looked up via `dlopen`/`LoadLibrary` inside each native addon.
pub const ENTRYPOINT_SYMBOL: &[u8] = b"beichen_native_addon_init\0";

/// Binary host-call opcodes passed to [`HostCallFn`].
pub const HOST_OP_JSON: u32 = 1;
/// `[eid: i32 LE][packet_id: i32 LE][raw_body_bytes...]` → `0` on ok.
pub const HOST_OP_SEND_RAW_PACKET_BIN: u32 = 2;
/// `[world_len: u16 LE][world_utf8...][packet_id: i32 LE][raw_body_bytes...]` (`world_len == 0` → all).
pub const HOST_OP_BROADCAST_RAW_PACKET_BIN: u32 = 3;
/// `[world_len: u16 LE][world_utf8...][x: i32 LE][y: i32 LE][z: i32 LE]` → `[state_id: u32 LE]` (`u32::MAX` if unloaded).
pub const HOST_OP_GET_BLOCK_STATE_ID_BIN: u32 = 4;
/// `[world_len: u16 LE][world_utf8...][x: i32 LE][y: i32 LE][z: i32 LE][state_id: u32 LE][flags: u8]` → `[ok: u8]`.
pub const HOST_OP_SET_BLOCK_STATE_ID_BIN: u32 = 5;
/// Non-loading block-state ID read (never triggers synchronous chunk load/generation):
/// `[world_len: u16 LE][world_utf8...][x: i32 LE][y: i32 LE][z: i32 LE]` → `[state_id: u32 LE]` (`u32::MAX` if unloaded).
pub const HOST_OP_GET_BLOCK_STATE_ID_IF_LOADED_BIN: u32 = 6;

/// Return status codes across the C-ABI.
pub const STATUS_OK: i32 = 0;
pub const STATUS_ERR: i32 = -1;
pub const STATUS_UNSUPPORTED: i32 = -2;

/// Callback used to copy response bytes across the FFI boundary without
/// transferring allocator ownership.
pub type WriteBytesFn =
    unsafe extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize);

/// Host invocation callback provided inside [`HostHandle`].
pub type HostCallFn = unsafe extern "C" fn(
    host_ctx: *mut c_void,
    op: u32,
    req_ptr: *const u8,
    req_len: usize,
    resp_cb: Option<WriteBytesFn>,
    resp_ctx: *mut c_void,
) -> i32;

/// Scoped handle to BeichenMC's tick-thread host operations.
/// Valid ONLY during the synchronous addon callback that received it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostHandle {
    pub ctx: *mut c_void,
    pub call: HostCallFn,
}

/// Entrypoint function signature exported by a native addon library.
pub type AddonInitFn = unsafe extern "C" fn(
    host: HostHandle,
    config_ptr: *const u8,
    config_len: usize,
    out_vtable: *mut AddonVtable,
) -> i32;

/// Vtable populated by [`AddonInitFn`] and invoked by the host.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AddonVtable {
    pub abi_version: u32,
    pub addon_ctx: *mut c_void,
    pub name_ptr: *const u8,
    pub name_len: usize,
    /// Called once after initialization with host access. Return `0` on success.
    pub on_enable: unsafe extern "C" fn(addon_ctx: *mut c_void, host: HostHandle) -> i32,
    /// Called once during server shutdown while players are still online.
    pub on_disable: unsafe extern "C" fn(addon_ctx: *mut c_void, host: HostHandle),
    /// Called once every server tick (20 TPS) after entity tracking.
    pub on_tick: unsafe extern "C" fn(addon_ctx: *mut c_void, host: HostHandle, tick: u64),
    /// Called for every listened [`NativeEventKind`]. Payload is JSON-encoded [`NativeEvent`];
    /// response (optional) is JSON-encoded [`NativeEventOutcome`].
    pub on_event: unsafe extern "C" fn(
        addon_ctx: *mut c_void,
        host: HostHandle,
        kind: u32,
        payload_ptr: *const u8,
        payload_len: usize,
        resp_cb: Option<WriteBytesFn>,
        resp_ctx: *mut c_void,
    ) -> i32,
    /// Called when a command owned by this addon is dispatched.
    /// Request: JSON [`CommandRequest`]; response: JSON [`CommandResponse`].
    pub on_command: unsafe extern "C" fn(
        addon_ctx: *mut c_void,
        host: HostHandle,
        req_ptr: *const u8,
        req_len: usize,
        resp_cb: Option<WriteBytesFn>,
        resp_ctx: *mut c_void,
    ) -> i32,
    /// Called for dynamic tab-completion on commands owned by this addon.
    /// Request: JSON [`TabCompleteRequest`]; response: JSON [`TabCompleteResponse`].
    pub on_tab_complete: unsafe extern "C" fn(
        addon_ctx: *mut c_void,
        host: HostHandle,
        req_ptr: *const u8,
        req_len: usize,
        resp_cb: Option<WriteBytesFn>,
        resp_ctx: *mut c_void,
    ) -> i32,
    /// Returns the live bitmask of [`event_mask`] bits this addon wants delivered.
    pub listened_events: unsafe extern "C" fn(addon_ctx: *mut c_void) -> u64,
    /// Returns `true` if this addon owns the given command root (lowercase, no leading `/`).
    pub owns_command:
        unsafe extern "C" fn(addon_ctx: *mut c_void, label_ptr: *const u8, label_len: usize) -> bool,
    /// Called once when the addon is unloaded to free `addon_ctx`.
    pub destroy: unsafe extern "C" fn(addon_ctx: *mut c_void),
}

/// Helper `WriteBytesFn` targeting a `Vec<u8>`.
///
/// # Safety
/// `ctx` must point to a valid `&mut Vec<u8>`.
pub unsafe extern "C" fn write_to_vec(ctx: *mut c_void, data: *const u8, len: usize) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    // SAFETY: caller guarantees `ctx` points to a valid `Vec<u8>` and `data..data+len` is readable.
    let out = unsafe { &mut *(ctx as *mut Vec<u8>) };
    let slice = unsafe { core::slice::from_raw_parts(data, len) };
    out.extend_from_slice(slice);
}

/// Write `bytes` into an optional FFI callback.
///
/// # Safety
/// `cb` and `ctx` must satisfy the callback's contract.
#[inline]
pub unsafe fn emit_bytes(cb: Option<WriteBytesFn>, ctx: *mut c_void, bytes: &[u8]) {
    if let Some(f) = cb {
        unsafe { f(ctx, bytes.as_ptr(), bytes.len()) };
    }
}

impl HostHandle {
    /// Invoke a raw binary host opcode and collect its response bytes.
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn call_raw(&self, op: u32, req: &[u8]) -> Result<Vec<u8>, i32> {
        let mut out = Vec::new();
        let rc = unsafe {
            (self.call)(
                self.ctx,
                op,
                req.as_ptr(),
                req.len(),
                Some(write_to_vec),
                (&mut out as *mut Vec<u8>).cast::<c_void>(),
            )
        };
        if rc == STATUS_OK {
            Ok(out)
        } else {
            Err(rc)
        }
    }

    /// Invoke a structured JSON [`HostRequest`] and decode [`HostResponse`].
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn call_json(&self, req: &HostRequest) -> Result<HostResponse, String> {
        let bytes = serde_json::to_vec(req).map_err(|e| format!("encode request: {e}"))?;
        let raw = unsafe { self.call_raw(HOST_OP_JSON, &bytes) }
            .map_err(|rc| format!("host call failed with status {rc}"))?;
        serde_json::from_slice(&raw).map_err(|e| format!("decode response: {e}"))
    }

    /// Fast-path raw clientbound packet send to one player (`eid`).
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn send_raw_packet(&self, eid: i32, packet_id: i32, body: &[u8]) -> bool {
        let mut buf = Vec::with_capacity(8 + body.len());
        buf.extend_from_slice(&eid.to_le_bytes());
        buf.extend_from_slice(&packet_id.to_le_bytes());
        buf.extend_from_slice(body);
        unsafe { self.call_raw(HOST_OP_SEND_RAW_PACKET_BIN, &buf) }.is_ok()
    }

    /// Fast-path raw clientbound packet broadcast (`world == ""` → all players).
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn broadcast_raw_packet(&self, world: &str, packet_id: i32, body: &[u8]) -> bool {
        let w = world.as_bytes();
        let Ok(wlen) = u16::try_from(w.len()) else {
            return false;
        };
        let mut buf = Vec::with_capacity(2 + w.len() + 4 + body.len());
        buf.extend_from_slice(&wlen.to_le_bytes());
        buf.extend_from_slice(w);
        buf.extend_from_slice(&packet_id.to_le_bytes());
        buf.extend_from_slice(body);
        unsafe { self.call_raw(HOST_OP_BROADCAST_RAW_PACKET_BIN, &buf) }.is_ok()
    }

    /// Fast-path block-state ID read (`None` if world unknown or chunk unloaded).
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn get_block_state_id(&self, world: &str, x: i32, y: i32, z: i32) -> Option<u32> {
        let w = world.as_bytes();
        let wlen = u16::try_from(w.len()).ok()?;
        let mut buf = Vec::with_capacity(2 + w.len() + 12);
        buf.extend_from_slice(&wlen.to_le_bytes());
        buf.extend_from_slice(w);
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
        buf.extend_from_slice(&z.to_le_bytes());
        let out = unsafe { self.call_raw(HOST_OP_GET_BLOCK_STATE_ID_BIN, &buf) }.ok()?;
        if out.len() < 4 {
            return None;
        }
        let id = u32::from_le_bytes([out[0], out[1], out[2], out[3]]);
        (id != u32::MAX).then_some(id)
    }

    /// Fast-path non-loading block-state ID read (`None` if world unknown or chunk not currently loaded).
    /// Never triggers synchronous chunk generation/loading on the tick thread.
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn get_block_state_id_if_loaded(&self, world: &str, x: i32, y: i32, z: i32) -> Option<u32> {
        let w = world.as_bytes();
        let wlen = u16::try_from(w.len()).ok()?;
        let mut buf = Vec::with_capacity(2 + w.len() + 12);
        buf.extend_from_slice(&wlen.to_le_bytes());
        buf.extend_from_slice(w);
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
        buf.extend_from_slice(&z.to_le_bytes());
        let out = unsafe { self.call_raw(HOST_OP_GET_BLOCK_STATE_ID_IF_LOADED_BIN, &buf) }.ok()?;
        if out.len() < 4 {
            return None;
        }
        let id = u32::from_le_bytes([out[0], out[1], out[2], out[3]]);
        (id != u32::MAX).then_some(id)
    }

    /// Fast-path block-state ID write (`flags`: bit 0 = notify neighbors).
    ///
    /// # Safety
    /// Must only be called synchronously while this handle is active on the tick thread.
    pub unsafe fn set_block_state_id(
        &self,
        world: &str,
        x: i32,
        y: i32,
        z: i32,
        state_id: u32,
        flags: u8,
    ) -> bool {
        let w = world.as_bytes();
        let Ok(wlen) = u16::try_from(w.len()) else {
            return false;
        };
        let mut buf = Vec::with_capacity(2 + w.len() + 17);
        buf.extend_from_slice(&wlen.to_le_bytes());
        buf.extend_from_slice(w);
        buf.extend_from_slice(&x.to_le_bytes());
        buf.extend_from_slice(&y.to_le_bytes());
        buf.extend_from_slice(&z.to_le_bytes());
        buf.extend_from_slice(&state_id.to_le_bytes());
        buf.push(flags);
        unsafe { self.call_raw(HOST_OP_SET_BLOCK_STATE_ID_BIN, &buf) }
            .ok()
            .and_then(|v| v.first().copied())
            .is_some_and(|b| b != 0)
    }
}

//! Bedrock Edition binary I/O primitives.
//!
//! Unlike Java Edition (which is strictly big-endian), Bedrock Edition uses:
//! - Little-endian fixed-width integers & IEEE-754 floats (`i16/u16/i32/u32/i64/u64/f32/f64`).
//! - Unsigned LEB128 VarUInt32 / VarUInt64 and ZigZag-encoded signed VarInt32 / VarInt64.
//! - Mixed-endian UUIDs (two little-endian `u64`s: `msb_le`, then `lsb_le`).
//! - VarUInt32-length-prefixed UTF-8 strings and byte slices.

use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum BedrockIoError {
    #[error("unexpected EOF while reading {0}")]
    Eof(&'static str),
    #[error("varint overflow ({0})")]
    VarIntOverflow(&'static str),
    #[error("invalid UTF-8 string")]
    InvalidUtf8,
    #[error("length {0} exceeds cap {1}")]
    LengthLimit(usize, usize),
    #[error("invalid packet data: {0}")]
    Invalid(&'static str),
}

pub type IoResult<T> = Result<T, BedrockIoError>;

/// 3D floating-point vector (`f32` LE x, y, z).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec3f {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3f {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
}

/// 2D floating-point vector (`f32` LE x, y).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec2f {
    pub x: f32,
    pub y: f32,
}

/// Bedrock integer block coordinates (`x, y, z`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BedrockBlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BedrockBlockPos {
    pub fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }
}

/// Zero-copy slice reader for Bedrock wire packets.
pub struct BedrockReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BedrockReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    pub fn read_exact(&mut self, len: usize) -> IoResult<&'a [u8]> {
        if self.remaining() < len {
            return Err(BedrockIoError::Eof("slice"));
        }
        let s = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    pub fn read_u8(&mut self) -> IoResult<u8> {
        Ok(self.read_exact(1)?[0])
    }

    pub fn read_i8(&mut self) -> IoResult<i8> {
        Ok(self.read_u8()? as i8)
    }

    pub fn read_bool(&mut self) -> IoResult<bool> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u16_le(&mut self) -> IoResult<u16> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn read_i16_le(&mut self) -> IoResult<i16> {
        let b = self.read_exact(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    pub fn read_u32_le(&mut self) -> IoResult<u32> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_i32_le(&mut self) -> IoResult<i32> {
        let b = self.read_exact(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_i32_be(&mut self) -> IoResult<i32> {
        let b = self.read_exact(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64_le(&mut self) -> IoResult<u64> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_i64_le(&mut self) -> IoResult<i64> {
        let b = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_f32_le(&mut self) -> IoResult<f32> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_f64_le(&mut self) -> IoResult<f64> {
        let b = self.read_exact(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_var_u32(&mut self) -> IoResult<u32> {
        let mut out = 0u32;
        for shift in (0..35).step_by(7) {
            let b = self.read_u8()?;
            if shift == 28 && (b & 0xF0) != 0 {
                return Err(BedrockIoError::VarIntOverflow("u32"));
            }
            out |= u32::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
        }
        Err(BedrockIoError::VarIntOverflow("u32"))
    }

    pub fn read_var_i32(&mut self) -> IoResult<i32> {
        let raw = self.read_var_u32()?;
        Ok(((raw >> 1) as i32) ^ -((raw & 1) as i32))
    }

    pub fn read_var_u64(&mut self) -> IoResult<u64> {
        let mut out = 0u64;
        for shift in (0..70).step_by(7) {
            let b = self.read_u8()?;
            if shift == 63 && (b & 0xFE) != 0 {
                return Err(BedrockIoError::VarIntOverflow("u64"));
            }
            out |= u64::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
        }
        Err(BedrockIoError::VarIntOverflow("u64"))
    }

    pub fn read_var_i64(&mut self) -> IoResult<i64> {
        let raw = self.read_var_u64()?;
        Ok(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }

    /// Read an unsigned LEB128 varint up to 128 bits (used by BDS 2225+ 66-flag `PlayerAuthInput`).
    pub fn read_var_u128(&mut self) -> IoResult<u128> {
        let mut out = 0u128;
        for shift in (0..133).step_by(7) {
            let b = self.read_u8()?;
            if shift == 126 && (b & 0xFC) != 0 {
                return Err(BedrockIoError::VarIntOverflow("u128"));
            }
            out |= u128::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
        }
        Err(BedrockIoError::VarIntOverflow("u128"))
    }

    pub fn read_bytes(&mut self, max_len: usize) -> IoResult<&'a [u8]> {
        let len = self.read_var_u32()? as usize;
        if len > max_len {
            return Err(BedrockIoError::LengthLimit(len, max_len));
        }
        self.read_exact(len)
    }

    pub fn read_string(&mut self, max_len: usize) -> IoResult<String> {
        let raw = self.read_bytes(max_len)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| BedrockIoError::InvalidUtf8)
    }

    /// Read a Bedrock mixed-endian UUID (`u64 LE msb`, `u64 LE lsb`).
    pub fn read_uuid(&mut self) -> IoResult<Uuid> {
        let msb = self.read_u64_le()?;
        let lsb = self.read_u64_le()?;
        Ok(Uuid::from_u64_pair(msb, lsb))
    }

    pub fn read_vec3f(&mut self) -> IoResult<Vec3f> {
        Ok(Vec3f {
            x: self.read_f32_le()?,
            y: self.read_f32_le()?,
            z: self.read_f32_le()?,
        })
    }

    pub fn read_vec2f(&mut self) -> IoResult<Vec2f> {
        Ok(Vec2f {
            x: self.read_f32_le()?,
            y: self.read_f32_le()?,
        })
    }

    /// Standard Bedrock network block position (`ZigZag x`, `VarUInt32 y`, `ZigZag z`).
    pub fn read_u_block_pos(&mut self) -> IoResult<BedrockBlockPos> {
        let x = self.read_var_i32()?;
        let y = self.read_var_u32()? as i32;
        let z = self.read_var_i32()?;
        Ok(BedrockBlockPos { x, y, z })
    }

    /// Signed Bedrock block position (`ZigZag x`, `ZigZag y`, `ZigZag z`).
    pub fn read_s_block_pos(&mut self) -> IoResult<BedrockBlockPos> {
        let x = self.read_var_i32()?;
        let y = self.read_var_i32()?;
        let z = self.read_var_i32()?;
        Ok(BedrockBlockPos { x, y, z })
    }
}

/// Owned byte buffer writer for Bedrock wire packets.
#[derive(Debug, Default)]
pub struct BedrockWriter {
    buf: Vec<u8>,
}

impl BedrockWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn write_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn write_u16_le(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i16_le(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u32_le(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32_le(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32_be(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn write_u64_le(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i64_le(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f32_le(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f64_le(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_var_u32(&mut self, mut v: u32) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub fn write_var_i32(&mut self, v: i32) {
        let zz = ((v << 1) ^ (v >> 31)) as u32;
        self.write_var_u32(zz);
    }

    pub fn write_var_u64(&mut self, mut v: u64) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub fn write_var_i64(&mut self, v: i64) {
        let zz = ((v << 1) ^ (v >> 63)) as u64;
        self.write_var_u64(zz);
    }

    /// Write an unsigned LEB128 varint up to 128 bits (used by BDS 2225+ 66-flag `PlayerAuthInput`).
    pub fn write_var_u128(&mut self, mut v: u128) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_var_u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    pub fn write_uuid(&mut self, uuid: Uuid) {
        let (msb, lsb) = uuid.as_u64_pair();
        self.write_u64_le(msb);
        self.write_u64_le(lsb);
    }

    pub fn write_vec3f(&mut self, v: Vec3f) {
        self.write_f32_le(v.x);
        self.write_f32_le(v.y);
        self.write_f32_le(v.z);
    }

    pub fn write_vec2f(&mut self, v: Vec2f) {
        self.write_f32_le(v.x);
        self.write_f32_le(v.y);
    }

    pub fn write_u_block_pos(&mut self, p: BedrockBlockPos) {
        self.write_var_i32(p.x);
        self.write_var_u32(p.y as u32);
        self.write_var_i32(p.z);
    }

    pub fn write_s_block_pos(&mut self, p: BedrockBlockPos) {
        self.write_var_i32(p.x);
        self.write_var_i32(p.y);
        self.write_var_i32(p.z);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_varint_final_byte_excess_bits() {
        // Max valid u32 (0xFFFF_FFFF) uses 0x0F in byte 5; 0x10 sets bit 32 and must error.
        let mut ok32 = BedrockReader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);
        assert_eq!(ok32.read_var_u32().unwrap(), u32::MAX);
        let mut bad32 = BedrockReader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x10]);
        assert!(matches!(bad32.read_var_u32(), Err(BedrockIoError::VarIntOverflow("u32"))));

        // Max valid u64 uses 0x01 in byte 10; 0x02 sets bit 64 and must error.
        let mut ok64 = BedrockReader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]);
        assert_eq!(ok64.read_var_u64().unwrap(), u64::MAX);
        let mut bad64 = BedrockReader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02]);
        assert!(matches!(bad64.read_var_u64(), Err(BedrockIoError::VarIntOverflow("u64"))));

        // Max valid u128 uses 0x03 in byte 19; 0x04 sets bit 128 and must error.
        let mut buf_ok = [0xFFu8; 19];
        buf_ok[18] = 0x03;
        assert_eq!(BedrockReader::new(&buf_ok).read_var_u128().unwrap(), u128::MAX);
        let mut buf_bad = [0xFFu8; 19];
        buf_bad[18] = 0x04;
        assert!(matches!(
            BedrockReader::new(&buf_bad).read_var_u128(),
            Err(BedrockIoError::VarIntOverflow("u128"))
        ));
    }
}

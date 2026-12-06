//! Entity rotation writes from an untrusted source (a client packet, a command argument, a plugin call, a save file).
//!
//! Vanilla funnels every rotation write through `Entity.setYRot` / `Entity.setXRot`, which discard a non-finite value
//! (`Entity`) and clamp the pitch, so no NaN or infinity ever reaches the stored rotation. These helpers
//! give the port's plain `f32` fields the same behaviour. Cost: one `is_finite` test and (pitch) one `fmod` and clamp per
//! write, no allocation.

/// `Entity.setYRot` (`Entity`): a non-finite yaw is discarded and the stored value stays.
#[inline]
pub fn set_y_rot(current: &mut f32, y_rot: f32) {
    if y_rot.is_finite() {
        *current = y_rot;
    }
}

/// `Entity.setXRot` (`Entity`): a non-finite pitch is discarded; a finite one is `xRot % 360` clamped to
/// `[-90, 90]`.
#[inline]
pub fn set_x_rot(current: &mut f32, x_rot: f32) {
    if x_rot.is_finite() {
        *current = (x_rot % 360.0).clamp(-90.0, 90.0);
    }
}

/// `(yaw, pitch)` after `setYRot(requested.0)` and `setXRot(requested.1)` on an entity that has `current`.
#[inline]
pub fn settled(current: (f32, f32), requested: (f32, f32)) -> (f32, f32) {
    let (mut y, mut x) = current;
    set_y_rot(&mut y, requested.0);
    set_x_rot(&mut x, requested.1);
    (y, x)
}

/// The pitch `Entity.absSnapRotationTo` stores (`Entity`): `Mth.clamp(xRot, -90, 90) % 360`; after the clamp
/// the `% 360` is the identity, so it is not evaluated. The caller has already refused a non-finite pitch
/// (`ServerGamePacketListenerImpl.containsInvalidValues`).
#[inline]
pub fn snap_x_rot(x_rot: f32) -> f32 {
    x_rot.clamp(-90.0, 90.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn y_rot_discards_non_finite() {
        let mut y = 12.5;
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            set_y_rot(&mut y, bad);
            assert_eq!(y, 12.5);
        }
        set_y_rot(&mut y, -170.0);
        assert_eq!(y, -170.0);
    }

    #[test]
    fn x_rot_discards_non_finite_and_clamps() {
        let mut x = 10.0;
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            set_x_rot(&mut x, bad);
            assert_eq!(x, 10.0);
        }
        set_x_rot(&mut x, 170.0);
        assert_eq!(x, 90.0);
        set_x_rot(&mut x, -400.0);
        assert_eq!(x, -40.0);
        assert_eq!(snap_x_rot(170.0), 90.0);
        assert_eq!(snap_x_rot(-95.0), -90.0);
        assert_eq!(snap_x_rot(33.0), 33.0);
    }

    #[test]
    fn settled_keeps_what_the_setters_discard() {
        assert_eq!(settled((10.0, 20.0), (f32::NAN, f32::INFINITY)), (10.0, 20.0));
        assert_eq!(settled((10.0, 20.0), (-45.0, 120.0)), (-45.0, 90.0));
    }
}

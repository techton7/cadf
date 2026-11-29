//! Pure `no_std` CAD coordinate math: Arbitrary Axis Algorithm (OCS <-> WCS)
//! and extrusion normal canonicalization.

use core::f64::consts::{FRAC_2_PI, TAU};
#[cfg(not(feature = "std"))]
use core::f64::consts::{FRAC_PI_2, PI};

use cadf::DEFAULT_EXTRUSION_NORMAL;

/// Pure `no_std` IEEE-754 absolute value.
#[must_use]
pub(crate) fn abs_f64(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & !(1u64 << 63))
}

/// Pure `no_std` square root for non-negative finite `f64` values.
#[must_use]
pub(crate) fn sqrt_f64(x: f64) -> f64 {
    #[cfg(feature = "std")]
    {
        x.sqrt()
    }
    #[cfg(not(feature = "std"))]
    {
        if x <= 0.0 || !x.is_finite() {
            return if x == 0.0 { 0.0 } else { f64::NAN };
        }
        let mut y = f64::from_bits((x.to_bits() >> 1) + (0x3ff0_0000_0000_0000u64 >> 1));
        for _ in 0..8 {
            y = 0.5 * (y + x / y);
        }
        y
    }
}

/// Pure `no_std` IEEE-754 `floor(x)`.
#[must_use]
pub(crate) fn floor_f64(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let sign = (bits >> 63) != 0;
    let exp = ((bits >> 52) & 0x7FF) as i32 - 1023;
    if exp < 0 {
        return if sign { -1.0 } else { 0.0 };
    }
    if exp >= 52 {
        return x;
    }
    let frac_mask = (1u64 << (52 - exp)) - 1;
    let trunc = f64::from_bits(bits & !frac_mask);
    if sign && (bits & frac_mask) != 0 {
        trunc - 1.0
    } else {
        trunc
    }
}

/// Pure `no_std` `(sin(angle), cos(angle))` with `< 1e-15` accuracy.
#[must_use]
pub(crate) fn sin_cos_f64(angle: f64) -> (f64, f64) {
    if !angle.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    if angle == 0.0 {
        return (0.0, 1.0);
    }
    let pio2_hi = f64::from_bits(0x3FF9_21FB_5440_0000);
    let pio2_mid = f64::from_bits(0x3DD0_B461_1A60_0000);
    let pio2_lo = f64::from_bits(0x3BA3_198A_2E03_7073);

    let x = if abs_f64(angle) > 1_000_000.0 {
        angle % TAU
    } else {
        angle
    };
    let n_f = floor_f64(x * FRAC_2_PI + 0.5);
    let n = n_f as i64;
    let r = ((x - n_f * pio2_hi) - n_f * pio2_mid) - n_f * pio2_lo;
    let r2 = r * r;

    let s = r
        * (1.0
            + r2 * (-1.0 / 6.0
                + r2 * (1.0 / 120.0
                    + r2 * (-1.0 / 5_040.0
                        + r2 * (1.0 / 362_880.0
                            + r2 * (-1.0 / 39_916_800.0
                                + r2 * (1.0 / 6_227_020_800.0
                                    + r2 * (-1.0 / 1_307_674_368_000.0))))))));
    let c = 1.0
        + r2 * (-0.5
            + r2 * (1.0 / 24.0
                + r2 * (-1.0 / 720.0
                    + r2 * (1.0 / 40_320.0
                        + r2 * (-1.0 / 3_628_800.0
                            + r2 * (1.0 / 479_001_600.0 + r2 * (-1.0 / 87_178_291_200.0)))))));

    match n.rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Pure `no_std` `atan(x)` using range reduction and degree-13 odd polynomial approximation.
#[must_use]
pub(crate) fn atan_f64(x: f64) -> f64 {
    #[cfg(feature = "std")]
    {
        x.atan()
    }
    #[cfg(not(feature = "std"))]
    {
        if !x.is_finite() {
            return if x.is_nan() {
                f64::NAN
            } else if x.is_sign_positive() {
                FRAC_PI_2
            } else {
                -FRAC_PI_2
            };
        }
        let sign = if x < 0.0 { -1.0 } else { 1.0 };
        let ax = abs_f64(x);
        // Reduce to [0, tan(pi/12)] via identity atan(x) = atan(c) + atan((x-c)/(1+cx))
        let res = if ax > 2.414_213_562_373_095 {
            FRAC_PI_2 - atan_small(1.0 / ax)
        } else if ax > 0.414_213_562_373_095_03 {
            core::f64::consts::FRAC_PI_4 + atan_small((ax - 1.0) / (ax + 1.0))
        } else {
            atan_small(ax)
        };
        sign * res
    }
}

#[cfg(not(feature = "std"))]
fn atan_small(z: f64) -> f64 {
    let z2 = z * z;
    z * (1.0
        + z2 * (-1.0 / 3.0
            + z2 * (1.0 / 5.0
                + z2 * (-1.0 / 7.0
                    + z2 * (1.0 / 9.0
                        + z2 * (-1.0 / 11.0
                            + z2 * (1.0 / 13.0 + z2 * (-1.0 / 15.0 + z2 * (1.0 / 17.0)))))))))
}

/// Pure `no_std` `atan2(y, x)`.
#[must_use]
pub(crate) fn atan2_f64(y: f64, x: f64) -> f64 {
    #[cfg(feature = "std")]
    {
        y.atan2(x)
    }
    #[cfg(not(feature = "std"))]
    {
        if x > 0.0 {
            atan_f64(y / x)
        } else if x < 0.0 {
            if y >= 0.0 {
                atan_f64(y / x) + PI
            } else {
                atan_f64(y / x) - PI
            }
        } else if y > 0.0 {
            FRAC_PI_2
        } else if y < 0.0 {
            -FRAC_PI_2
        } else {
            0.0
        }
    }
}

/// 3D cross product `a x b`.
#[must_use]
pub(crate) fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// 3D dot product `a . b`.
#[must_use]
pub(crate) fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Normalizes a 3D vector, returning [`DEFAULT_EXTRUSION_NORMAL`] if zero or non-finite.
#[must_use]
pub(crate) fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let len = sqrt_f64(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    if len == 0.0 || !len.is_finite() {
        DEFAULT_EXTRUSION_NORMAL
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

/// Normalizes an extrusion vector to unit length, returning `None` when it is within `eps`
/// of the default `+Z` normal `[0.0, 0.0, 1.0]` (or when `normal` is zero/non-finite).
#[must_use]
pub fn normalize_unit_extrusion(normal: [f64; 3], eps: f64) -> Option<[f64; 3]> {
    let len = sqrt_f64(normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]);
    if len == 0.0 || !len.is_finite() {
        return None;
    }
    let unit = [normal[0] / len, normal[1] / len, normal[2] / len];
    let tol = if eps.is_finite() && eps >= 0.0 {
        eps
    } else {
        0.0
    };
    if abs_f64(unit[0]) <= tol && abs_f64(unit[1]) <= tol && abs_f64(unit[2] - 1.0) <= tol {
        None
    } else {
        Some(unit)
    }
}

/// Computes the orthonormal right-handed OCS basis `(u, v, w)` for `normal` using the
/// standard CAD Arbitrary Axis Algorithm (`threshold = 1.0 / 64.0`).
#[must_use]
pub fn arbitrary_axis_basis(normal: [f64; 3]) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let w = normalize3(normal);
    let threshold = 1.0 / 64.0;
    let ref_axis = if abs_f64(w[0]) < threshold && abs_f64(w[1]) < threshold {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let u = normalize3(cross3(ref_axis, w));
    let v = normalize3(cross3(w, u));
    (u, v, w)
}

/// Transforms a 3D point from Object Coordinate System (OCS) defined by `normal` into WCS.
#[must_use]
pub fn ocs_to_wcs(point: [f64; 3], normal: [f64; 3]) -> [f64; 3] {
    let (u, v, w) = arbitrary_axis_basis(normal);
    [
        point[0] * u[0] + point[1] * v[0] + point[2] * w[0],
        point[0] * u[1] + point[1] * v[1] + point[2] * w[1],
        point[0] * u[2] + point[1] * v[2] + point[2] * w[2],
    ]
}

/// Transforms a 3D point from World Coordinate System (WCS) into the OCS defined by `normal`.
#[must_use]
pub fn wcs_to_ocs(point: [f64; 3], normal: [f64; 3]) -> [f64; 3] {
    let (u, v, w) = arbitrary_axis_basis(normal);
    [dot3(point, u), dot3(point, v), dot3(point, w)]
}

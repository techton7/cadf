//! Explicit bidirectional mapping between [`cadf::Units`] and DWG/DXF `$INSUNITS` codes.
//!
//! CADF `Units` tags `11..=14` (`Microns`, `Decimeters`, `Decameters`, `Hectometers`)
//! correspond to `$INSUNITS` `13..=16` (skipping Angstroms=11 and Nanometers=12), so
//! adapters MUST use this explicit table rather than raw integer casts.

use cadf::Units;

/// Converts a [`cadf::Units`] variant to its canonical DWG/DXF `$INSUNITS` `u16` code.
#[must_use]
pub const fn cadf_units_to_insunits(units: Units) -> u16 {
    match units {
        Units::Unitless => 0,
        Units::Inches => 1,
        Units::Feet => 2,
        Units::Miles => 3,
        Units::Millimeters => 4,
        Units::Centimeters => 5,
        Units::Meters => 6,
        Units::Kilometers => 7,
        Units::Microinches => 8,
        Units::Mils => 9,
        Units::Yards => 10,
        Units::Microns => 13,
        Units::Decimeters => 14,
        Units::Decameters => 15,
        Units::Hectometers => 16,
    }
}

/// Converts a DWG/DXF `$INSUNITS` `u16` code to its corresponding [`cadf::Units`] variant,
/// returning `None` for unmapped codes (such as Angstroms `11`, Nanometers `12`, or `> 16`).
#[must_use]
pub const fn insunits_to_cadf_units(insunits: u16) -> Option<Units> {
    match insunits {
        0 => Some(Units::Unitless),
        1 => Some(Units::Inches),
        2 => Some(Units::Feet),
        3 => Some(Units::Miles),
        4 => Some(Units::Millimeters),
        5 => Some(Units::Centimeters),
        6 => Some(Units::Meters),
        7 => Some(Units::Kilometers),
        8 => Some(Units::Microinches),
        9 => Some(Units::Mils),
        10 => Some(Units::Yards),
        13 => Some(Units::Microns),
        14 => Some(Units::Decimeters),
        15 => Some(Units::Decameters),
        16 => Some(Units::Hectometers),
        _ => None,
    }
}

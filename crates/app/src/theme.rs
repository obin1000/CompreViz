//! Colours. The hues are ordered so that ones which often meet are easy to
//! tell apart, also with colour vision deficiencies.

use compreviz_core::Role;
use eframe::egui::{Color32, Visuals, lerp};

/// How strongly a part of the file is tinted. Neighbours of the same kind
/// alternate so that their boundary stays visible.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shade {
    Even,
    Odd,
    Strong,
}

impl Shade {
    pub fn alternating(index: u64) -> Self {
        if index.is_multiple_of(2) { Self::Even } else { Self::Odd }
    }
}

pub const LEGEND: [(Role, &str); 8] = [
    (Role::Literal, "Literal"),
    (Role::Copy, "Copy"),
    (Role::Table, "Code tables"),
    (Role::Framing, "Headers"),
    (Role::Checksum, "Checksum"),
    (Role::Marker, "End of block"),
    (Role::Padding, "Padding"),
    (Role::Error, "Not understood"),
];

pub fn role(role: Role, visuals: &Visuals) -> Color32 {
    let (light, dark) = match role {
        Role::Literal => (0x257de0, 0x338ced),
        Role::Copy => (0xf47230, 0xe76624),
        Role::Table => (0x00b894, 0x00a888),
        Role::Checksum => (0xf2a600, 0xd28e05),
        Role::Marker => (0xee7fac, 0xe24d8b),
        Role::Framing => (0x6a4ce2, 0x9887ef),
        Role::Error => (0xec4647, 0xeb6263),
        Role::Padding => (0x9a9a9a, 0x7c7c7c),
    };
    pick(light, dark, visuals)
}

/// Marks where a copy takes its data from.
pub fn source(visuals: &Visuals) -> Color32 {
    pick(0x008a17, 0x2fe04a, visuals)
}

pub fn selection(visuals: &Visuals) -> Color32 {
    pick(0x191919, 0xffffff, visuals)
}

pub fn surface(visuals: &Visuals) -> Color32 {
    pick(0xffffff, 0x191919, visuals)
}

/// Background for text; pale enough to keep the text readable.
pub fn fill(kind: Role, shade: Shade, visuals: &Visuals) -> Color32 {
    let amount = match shade {
        Shade::Even => 0.26,
        Shade::Odd => 0.42,
        Shade::Strong => 0.62,
    };
    mix(surface(visuals), role(kind, visuals), amount)
}

pub fn mix(from: Color32, to: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| lerp(f32::from(a)..=f32::from(b), amount).round() as u8;
    Color32::from_rgb(
        channel(from.r(), to.r()),
        channel(from.g(), to.g()),
        channel(from.b(), to.b()),
    )
}

fn pick(light: u32, dark: u32, visuals: &Visuals) -> Color32 {
    let [_, r, g, b] = if visuals.dark_mode { dark } else { light }.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

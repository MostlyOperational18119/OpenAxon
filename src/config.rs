//! Servo identity and the 95-byte configuration block.
//!
//! Every offset, scale factor and bit here was recovered from the original
//! `Axon_Servo_Programming_Software_v1.0.5.exe` (see `docs/PROTOCOL.md`).
//! Writing always works as read-modify-write: we only touch the bytes the
//! original program touches and leave everything else exactly as the servo
//! reported it.

use anyhow::{Result, bail};

/// Length of the configuration block for every known servo family.
pub const CONFIG_LEN: usize = 95;

/// Servo family, as reported by the identify command (`0x8A`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServoKind {
    /// Standard Axon servo (the original's "AAS" page, internal id 0x352).
    Aas,
    /// "UPL" family (internal id 0x357): inversion, power and ProPTL only.
    Upl,
    /// Recognised by the original (id 0x2F8) but never had a settings page.
    Legacy,
}

impl ServoKind {
    pub fn label(self) -> &'static str {
        match self {
            ServoKind::Aas => "Axon servo (AAS)",
            ServoKind::Upl => "Axon UPL",
            ServoKind::Legacy => "Legacy (unsupported settings)",
        }
    }
}

/// Result of the identify command: four raw bytes `[type, v1, v2, v3]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub raw: [u8; 4],
}

impl Identity {
    pub fn kind(&self) -> Option<ServoKind> {
        let [t, _, v2, _] = self.raw;
        match (t, v2) {
            (3, 1) => Some(ServoKind::Aas),
            (2, 1) => Some(ServoKind::Legacy),
            (4, _) => Some(ServoKind::Upl),
            _ => None,
        }
    }

    pub fn firmware_version(&self) -> String {
        let [_, a, b, c] = self.raw;
        format!("V{a:02X}{b:02X}{c:02X}")
    }
}

/// Raw configuration block as stored in the servo (and in `.svo` files).
#[derive(Clone, PartialEq, Eq)]
pub struct ConfigBlock(pub [u8; CONFIG_LEN]);

impl std::fmt::Debug for ConfigBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ConfigBlock({})", hex(&self.0))
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

impl ConfigBlock {
    pub fn from_slice(b: &[u8]) -> Result<Self> {
        if b.len() != CONFIG_LEN {
            bail!("config block must be {CONFIG_LEN} bytes, got {}", b.len());
        }
        let mut a = [0u8; CONFIG_LEN];
        a.copy_from_slice(b);
        Ok(Self(a))
    }

    /// `.svo` files are just the raw 95-byte block.
    pub fn load_svo(path: &std::path::Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        if data.len() < CONFIG_LEN {
            bail!("{} is too short to be a .svo file ({} bytes)", path.display(), data.len());
        }
        Self::from_slice(&data[..CONFIG_LEN])
    }

    pub fn save_svo(&self, path: &std::path::Path) -> Result<()> {
        std::fs::write(path, self.0)?;
        Ok(())
    }

    /// Model name stored at 0x40..0x48 (`*` is shown as a space).
    pub fn name(&self) -> String {
        self.0[0x40..0x48]
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| if b == b'*' { ' ' } else { b as char })
            .collect()
    }

    /// Production date (year, month, day).
    pub fn production_date(&self) -> (u16, u8, u8) {
        (2000 + self.0[0x32] as u16, self.0[0x31], self.0[0x30])
    }

    /// The original only enables "Default" (factory reset) for servos built
    /// in May 2020 or later.
    pub fn supports_factory_reset(&self) -> bool {
        let (y, m, _) = self.production_date();
        y > 2020 || (y == 2020 && m >= 5)
    }

    fn u16(&self, i: usize) -> u16 {
        u16::from_be_bytes([self.0[i], self.0[i + 1]])
    }

    fn set_u16(&mut self, i: usize, v: u16) {
        self.0[i..i + 2].copy_from_slice(&v.to_be_bytes());
    }
}

// ---------------------------------------------------------------- settings

/// Input pulse range (PPM) presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PulseRange {
    Us500To2500,
    Us900To2100,
    Us1100To1900,
}

impl PulseRange {
    pub const ALL: [PulseRange; 3] = [Self::Us500To2500, Self::Us900To2100, Self::Us1100To1900];

    pub fn label(self) -> &'static str {
        match self {
            Self::Us500To2500 => "500–2500 µs",
            Self::Us900To2100 => "900–2100 µs",
            Self::Us1100To1900 => "1100–1900 µs",
        }
    }

    fn raw(self) -> (u16, u16) {
        match self {
            Self::Us500To2500 => (0x3BD0, 0x0BF6),
            Self::Us900To2100 => (0x323E, 0x1588),
            Self::Us1100To1900 => (0x2D75, 0x1A51),
        }
    }
}

/// How the servo interprets the input signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalMode {
    Standard(PulseRange),
    /// 450–1050 µs.
    NarrowBand,
    /// Sanwa SSR, 130–470 µs.
    SanwaSsr,
}

impl SignalMode {
    pub fn label(self) -> String {
        match self {
            Self::Standard(r) => format!("Standard ({})", r.label()),
            Self::NarrowBand => "Narrow band (450–1050 µs)".into(),
            Self::SanwaSsr => "Sanwa SSR (130–470 µs)".into(),
        }
    }

    /// The original rescales the range slider when the signal mode changes so
    /// the physical travel stays similar. Returns the adjusted range.
    pub fn rescale_range(from: SignalMode, to: SignalMode, range: u8) -> u8 {
        let mut r = range as f64;
        match from {
            Self::NarrowBand => r *= 2.0,
            Self::SanwaSsr => r *= 2.47,
            Self::Standard(_) => {}
        }
        match to {
            Self::NarrowBand => r /= 2.0,
            Self::SanwaSsr => r *= 0.404_858_299_595_141_7,
            Self::Standard(_) => {}
        }
        (r.trunc() as i64).clamp(1, 255) as u8
    }
}

/// What the servo does when it loses its input signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossBehavior {
    Release,
    KeepPosition,
    GoNeutral,
}

impl LossBehavior {
    pub const ALL: [LossBehavior; 3] = [Self::Release, Self::KeepPosition, Self::GoNeutral];
    pub fn label(self) -> &'static str {
        match self {
            Self::Release => "Release",
            Self::KeepPosition => "Keep position",
            Self::GoNeutral => "Go to neutral",
        }
    }
}

/// Deadband / sensitivity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensitivity {
    UltraHigh,
    High,
    Medium,
    Low,
}

impl Sensitivity {
    pub const ALL: [Sensitivity; 4] = [Self::UltraHigh, Self::High, Self::Medium, Self::Low];
    pub fn label(self) -> &'static str {
        match self {
            Self::UltraHigh => "Ultra high",
            Self::High => "High",
            Self::Medium => "Medium",
            Self::Low => "Low",
        }
    }
    fn index(self) -> u8 {
        self as u8
    }
    fn from_index(i: u8) -> Self {
        Self::ALL[(i as usize).min(3)]
    }
}

/// One overload-protection stage, kept as the raw bytes the servo stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverloadLevel {
    /// Power limit, 0–255 (= 0–100 %).
    pub power: u8,
    /// Time before this stage kicks in, units of 0.102 s.
    pub time: u8,
}

impl OverloadLevel {
    /// Limits from the original UI: 29–100 % and 0–10.5 s.
    pub const POWER_MIN: u8 = 74;
    pub const TIME_MAX: u8 = 102;

    pub fn power_percent(&self) -> f64 {
        self.power as f64 * 100.0 / 255.0
    }
    pub fn seconds(&self) -> f64 {
        self.time as f64 * 0.102
    }
    pub fn power_from_percent(p: f64) -> u8 {
        (p * 2.55).round().clamp(Self::POWER_MIN as f64, 255.0) as u8
    }
    pub fn time_from_seconds(s: f64) -> u8 {
        (s / 0.102).round().clamp(0.0, Self::TIME_MAX as f64) as u8
    }
}

/// Settings for the standard ("AAS") servo family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AasSettings {
    /// Travel range, 1–255 (raw units).
    pub range: u8,
    /// Neutral (centre) offset, −127…127.
    pub neutral: i16,
    /// Maximum power, 100–255 (39 %–100 %).
    pub power: u8,
    /// Damping factor, 50–600.
    pub damping: u16,
    pub sensitivity: Sensitivity,
    pub inverted: bool,
    pub soft_start: bool,
    pub signal: SignalMode,
    pub loss: LossBehavior,
    pub overload_protection: bool,
    pub overload_levels: [OverloadLevel; 3],
}

impl AasSettings {
    pub const RANGE: (u8, u8) = (1, 255);
    pub const NEUTRAL: (i16, i16) = (-127, 127);
    pub const POWER: (u8, u8) = (100, 255);
    pub const DAMPING: (u16, u16) = (50, 600);

    pub fn power_percent(&self) -> f64 {
        self.power as f64 * 100.0 / 255.0
    }
}

/// Settings for the "UPL" servo family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UplSettings {
    pub inverted: bool,
    /// Maximum power, 100–255.
    pub power: u8,
    /// ProPTL, units of 0.1 s.
    pub pro_ptl: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settings {
    Aas(AasSettings),
    Upl(UplSettings),
}

const FLAGS: usize = 0x25;
const ALT_SET: usize = 0x26;

fn bit(b: u8, m: u8) -> bool {
    b & m == m
}

impl Settings {
    /// Decode the settings the original UI would show for this block.
    pub fn decode(kind: ServoKind, c: &ConfigBlock) -> Option<Settings> {
        let b = &c.0;
        match kind {
            ServoKind::Legacy => None,
            ServoKind::Upl => Some(Settings::Upl(UplSettings {
                inverted: bit(b[FLAGS], 0x02),
                power: b[0x12].max(AasSettings::POWER.0),
                pro_ptl: b[0x36],
            })),
            ServoKind::Aas => {
                let f = b[FLAGS];
                let signal = if bit(f, 0x08) {
                    SignalMode::NarrowBand
                } else if bit(f, 0x04) {
                    SignalMode::SanwaSsr
                } else {
                    // The original computes this in single precision.
                    let us = (c.u16(0) as f64 * 0.163_265_306_122_448_97) as f32;
                    SignalMode::Standard(if us > 2450.0 {
                        PulseRange::Us500To2500
                    } else if us > 2005.0 {
                        PulseRange::Us900To2100
                    } else {
                        PulseRange::Us1100To1900
                    })
                };
                let loss = if bit(f, 0x40) {
                    if bit(f, 0x20) { LossBehavior::GoNeutral } else { LossBehavior::KeepPosition }
                } else {
                    LossBehavior::Release
                };
                let sens = b[0x0C] >> 4;
                let alt = bit(b[ALT_SET], 0x40);
                let (power, damping) =
                    if alt { (b[0x13], c.u16(0x27)) } else { (b[0x12], c.u16(0x0A)) };
                let lvl = |i: usize| OverloadLevel { power: b[i], time: b[i + 1] };
                Some(Settings::Aas(AasSettings {
                    range: b[4].max(1),
                    neutral: (b[6] as i16 - 0x80).clamp(-127, 127),
                    power: power.max(AasSettings::POWER.0),
                    damping: damping.clamp(AasSettings::DAMPING.0, AasSettings::DAMPING.1),
                    sensitivity: Sensitivity::from_index(if sens > 1 { sens - 1 } else { 0 }),
                    inverted: bit(f, 0x02),
                    soft_start: bit(f, 0x10),
                    signal,
                    loss,
                    overload_protection: bit(f, 0x80),
                    overload_levels: [lvl(0x35), lvl(0x37), lvl(0x39)],
                }))
            }
        }
    }

    /// Patch these settings into `c`, exactly the bytes the original writes.
    pub fn apply(&self, c: &mut ConfigBlock) {
        match self {
            Settings::Upl(s) => {
                set_inversion(&mut c.0[FLAGS], s.inverted);
                c.0[0x12] = s.power;
                c.0[0x36] = s.pro_ptl;
            }
            Settings::Aas(s) => apply_aas(s, c),
        }
    }
}

/// Inversion flips bit 1 *and* toggles bit 0 whenever bit 1 changes.
fn set_inversion(flags: &mut u8, inverted: bool) {
    if bit(*flags, 0x02) != inverted {
        *flags ^= 0x02 | 0x01;
    }
}

fn apply_aas(s: &AasSettings, c: &mut ConfigBlock) {
    let f = &mut c.0[FLAGS];
    if s.soft_start { *f |= 0x10 } else { *f &= !0x10 }

    // Deviation from the original: it only ORs in the new NB/SSR bit, so
    // switching NB→SSR left both set (and the servo then read back as NB).
    // We clear the other bit.
    let (hi, lo) = match s.signal {
        SignalMode::NarrowBand => {
            *f = (*f & !0x04) | 0x08;
            (0x191F, 0x0AC4)
        }
        SignalMode::SanwaSsr => {
            *f = (*f & !0x08) | 0x04;
            (0x0B3E, 0x031C)
        }
        SignalMode::Standard(r) => {
            *f &= !0x0C;
            r.raw()
        }
    };
    c.set_u16(0, hi);
    c.set_u16(2, lo);
    c.0[4] = s.range;
    c.0[5] = s.range;

    set_inversion(&mut c.0[FLAGS], s.inverted);

    if s.overload_protection {
        c.0[FLAGS] |= 0x80;
        for (i, l) in s.overload_levels.iter().enumerate() {
            c.0[0x35 + 2 * i] = l.power;
            c.0[0x36 + 2 * i] = l.time;
        }
    } else {
        c.0[FLAGS] &= 0x7F;
    }

    let f = &mut c.0[FLAGS];
    match s.loss {
        LossBehavior::Release => *f &= 0x9F,
        LossBehavior::KeepPosition => *f = (*f & 0xDF) | 0x40,
        LossBehavior::GoNeutral => *f |= 0x60,
    }

    c.0[6] = (s.neutral + 0x80) as u8;
    c.0[0x0C] = (s.sensitivity.index() + 1) << 4;

    // Power is written to three slots, plus a derived one at 0x0F.
    c.0[0x11] = s.power;
    c.0[0x12] = s.power;
    c.0[0x13] = s.power;
    c.0[0x0F] = s.power.wrapping_sub(20);

    // Damping is written to four slots.
    for i in [0x0A, 0x27, 0x29, 0x2B] {
        c.set_u16(i, s.damping);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ConfigBlock {
        let mut b = [0u8; CONFIG_LEN];
        b[0..2].copy_from_slice(&0x3BD0u16.to_be_bytes());
        b[2..4].copy_from_slice(&0x0BF6u16.to_be_bytes());
        b[4] = 180;
        b[5] = 180;
        b[6] = 0x80 + 10;
        b[0x0A..0x0C].copy_from_slice(&300u16.to_be_bytes());
        b[0x0C] = 0x20;
        b[0x12] = 200;
        b[0x25] = 0x80 | 0x10;
        b[0x30] = 15;
        b[0x31] = 6;
        b[0x32] = 21;
        b[0x35] = 153;
        b[0x36] = 49;
        b[0x40..0x48].copy_from_slice(b"AXON*MAX");
        b[0x50] = 0xAB; // untouched byte
        ConfigBlock(b)
    }

    #[test]
    fn decode_basic() {
        let c = sample();
        let Some(Settings::Aas(s)) = Settings::decode(ServoKind::Aas, &c) else { panic!() };
        assert_eq!(s.range, 180);
        assert_eq!(s.neutral, 10);
        assert_eq!(s.damping, 300);
        assert_eq!(s.power, 200);
        assert_eq!(s.sensitivity, Sensitivity::High);
        assert!(s.soft_start && s.overload_protection && !s.inverted);
        assert_eq!(s.signal, SignalMode::Standard(PulseRange::Us500To2500));
        assert_eq!(s.loss, LossBehavior::Release);
        assert!((s.overload_levels[0].power_percent() - 60.0).abs() < 1e-9);
        assert_eq!(c.name(), "AXON MAX");
        assert_eq!(c.production_date(), (2021, 6, 15));
        assert!(c.supports_factory_reset());
    }

    #[test]
    fn roundtrip_is_stable() {
        let c = sample();
        let s = Settings::decode(ServoKind::Aas, &c).unwrap();
        let mut c2 = c.clone();
        s.apply(&mut c2);
        assert_eq!(Settings::decode(ServoKind::Aas, &c2).unwrap(), s);
        assert_eq!(c2.0[0x50], 0xAB);
        assert_eq!(c2.0[0x0F], 180);
        assert_eq!(&c2.0[0x27..0x29], &300u16.to_be_bytes());
    }

    #[test]
    fn inversion_toggles_bit0() {
        let mut f = 0x00;
        set_inversion(&mut f, true);
        assert_eq!(f, 0x03);
        set_inversion(&mut f, true);
        assert_eq!(f, 0x03);
        set_inversion(&mut f, false);
        assert_eq!(f, 0x00);
        let mut f = 0x01;
        set_inversion(&mut f, true);
        assert_eq!(f, 0x02);
    }

    #[test]
    fn signal_modes() {
        let c = sample();
        let Some(Settings::Aas(mut s)) = Settings::decode(ServoKind::Aas, &c) else { panic!() };
        for mode in [SignalMode::NarrowBand, SignalMode::SanwaSsr,
                     SignalMode::Standard(PulseRange::Us900To2100),
                     SignalMode::Standard(PulseRange::Us1100To1900)] {
            s.signal = mode;
            let mut c2 = c.clone();
            Settings::Aas(s.clone()).apply(&mut c2);
            let Some(Settings::Aas(d)) = Settings::decode(ServoKind::Aas, &c2) else { panic!() };
            assert_eq!(d.signal, mode);
        }
        assert_eq!(SignalMode::rescale_range(SignalMode::Standard(PulseRange::Us500To2500), SignalMode::NarrowBand, 180), 90);
    }

    #[test]
    fn loss_behavior_roundtrip() {
        let c = sample();
        let Some(Settings::Aas(mut s)) = Settings::decode(ServoKind::Aas, &c) else { panic!() };
        for l in LossBehavior::ALL {
            s.loss = l;
            let mut c2 = c.clone();
            Settings::Aas(s.clone()).apply(&mut c2);
            let Some(Settings::Aas(d)) = Settings::decode(ServoKind::Aas, &c2) else { panic!() };
            assert_eq!(d.loss, l);
        }
    }
}

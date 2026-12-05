use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

use openaxon::config::*;
use openaxon::firmware::{self, Firmware};
use openaxon::protocol::Programmer;
use openaxon::ServoState;

#[cfg(target_os = "macos")]
mod gui;

#[derive(Parser)]
#[command(name = "openaxon", version, about = "Program Axon servos without the Windows-only software")]
struct Cli {
    /// Print raw USB packets to stderr.
    #[arg(long, global = true)]
    trace: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the graphical interface (macOS).
    #[cfg(target_os = "macos")]
    Gui,
    /// Show adapter and servo information and current settings.
    Info,
    /// Read the servo's settings; optionally save them to a .svo file.
    Read {
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Also print the raw 95-byte block.
        #[arg(long)]
        raw: bool,
    },
    /// Change individual settings on the servo (others are left as they are).
    Set(SetArgs),
    /// Apply the settings stored in a .svo file to the servo.
    Write { file: PathBuf },
    /// Restore the servo's factory defaults.
    Reset,
    /// Flash a .sfw firmware file (e.g. to switch servo / continuous-rotation mode).
    Flash {
        file: PathBuf,
        /// Flash even if the servo's model can't be confirmed.
        #[arg(long)]
        force: bool,
    },
    /// Decrypt a .sfw file and print its contents (no device needed).
    Decrypt { file: PathBuf },
    /// Print the settings stored in a .svo file (no device needed).
    Show {
        file: PathBuf,
        #[arg(long, value_enum, default_value = "aas")]
        kind: KindArg,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Aas,
    Upl,
}

#[derive(Clone, Copy, ValueEnum)]
enum SignalArg {
    #[value(name = "500-2500")]
    Std500,
    #[value(name = "900-2100")]
    Std900,
    #[value(name = "1100-1900")]
    Std1100,
    NarrowBand,
    Ssr,
}

#[derive(Clone, Copy, ValueEnum)]
enum LossArg {
    Release,
    Hold,
    Neutral,
}

#[derive(Clone, Copy, ValueEnum)]
enum SensArg {
    UltraHigh,
    High,
    Medium,
    Low,
}

#[derive(clap::Args)]
struct SetArgs {
    /// Travel range, 1–255.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..))]
    range: Option<u8>,
    /// Neutral offset, -127..127.
    #[arg(long, allow_hyphen_values = true, value_parser = clap::value_parser!(i16).range(-127..=127))]
    neutral: Option<i16>,
    /// Maximum power in percent (39.2–100).
    #[arg(long)]
    power: Option<f64>,
    /// Damping factor, 50–600.
    #[arg(long, value_parser = clap::value_parser!(u16).range(50..=600))]
    damping: Option<u16>,
    #[arg(long, value_enum)]
    sensitivity: Option<SensArg>,
    #[arg(long)]
    inverted: Option<bool>,
    #[arg(long)]
    soft_start: Option<bool>,
    #[arg(long, value_enum)]
    signal: Option<SignalArg>,
    /// Behaviour when the input signal is lost.
    #[arg(long, value_enum)]
    loss: Option<LossArg>,
    #[arg(long)]
    overload_protection: Option<bool>,
    /// Overload stage N as "N:PERCENT:SECONDS", e.g. 1:60:4.9 (repeatable).
    #[arg(long, value_parser = parse_level)]
    overload_level: Vec<(usize, f64, f64)>,
    /// UPL only: ProPTL in seconds (0–25.5).
    #[arg(long)]
    pro_ptl: Option<f64>,
}

fn parse_level(s: &str) -> Result<(usize, f64, f64), String> {
    let p: Vec<&str> = s.split(':').collect();
    let err = || format!("expected N:PERCENT:SECONDS, got {s:?}");
    if p.len() != 3 {
        return Err(err());
    }
    let n: usize = p[0].parse().map_err(|_| err())?;
    if !(1..=3).contains(&n) {
        return Err("overload stage must be 1, 2 or 3".into());
    }
    Ok((n, p[1].parse().map_err(|_| err())?, p[2].parse().map_err(|_| err())?))
}

fn power_from_percent(p: f64) -> Result<u8> {
    let v = (p * 2.55).round();
    if !(100.0..=255.0).contains(&v) {
        bail!("power must be between 39.2 and 100 %");
    }
    Ok(v as u8)
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let trace = cli.trace;
    let Some(cmd) = cli.cmd else {
        #[cfg(target_os = "macos")]
        {
            gui::run();
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        {
            use clap::CommandFactory;
            Cli::command().print_help()?;
            return Ok(());
        }
    };

    match cmd {
        #[cfg(target_os = "macos")]
        Cmd::Gui => gui::run(),
        Cmd::Decrypt { file } => {
            let data = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            print!("{}", firmware::decrypt(&data)?);
        }
        Cmd::Show { file, kind } => {
            let block = ConfigBlock::load_svo(&file)?;
            let kind = match kind {
                KindArg::Aas => ServoKind::Aas,
                KindArg::Upl => ServoKind::Upl,
            };
            print_block(kind, &block);
        }
        Cmd::Info => {
            let mut p = Programmer::open(trace)?;
            if let Some(i) = &p.info {
                println!("Adapter:   {} {} {}", i.manufacturer, i.product, i.serial);
            }
            let s = p.read_servo()?;
            print_state(&s);
        }
        Cmd::Read { output, raw } => {
            let mut p = Programmer::open(trace)?;
            let s = p.read_servo()?;
            print_state(&s);
            if raw {
                println!("\nRaw: {}", hex(&s.config.0));
            }
            if let Some(path) = output {
                s.config.save_svo(&path)?;
                println!("\nSaved to {}", path.display());
            }
        }
        Cmd::Write { file } => {
            let block = ConfigBlock::load_svo(&file)?;
            let mut p = Programmer::open(trace)?;
            let s = p.read_servo()?;
            let settings = Settings::decode(s.kind, &block)
                .context("this servo type has no editable settings")?;
            p.write_settings(&settings)?;
            println!("Success: wrote settings from {}", file.display());
        }
        Cmd::Set(args) => {
            let mut p = Programmer::open(trace)?;
            let s = p.read_servo()?;
            let mut settings = s.settings.context("this servo type has no editable settings")?;
            apply_args(&mut settings, &args)?;
            p.write_settings(&settings)?;
            println!("Success: settings written.\n");
            print_state(&p.read_servo()?);
        }
        Cmd::Reset => {
            let mut p = Programmer::open(trace)?;
            let s = p.read_servo()?;
            if !s.config.supports_factory_reset() {
                bail!("factory reset is only supported on servos made in May 2020 or later");
            }
            p.factory_reset()?;
            println!("Success: factory defaults restored.");
        }
        Cmd::Flash { file, force } => {
            let fw = Firmware::load(&file)?;
            println!("Firmware for \"{}\" ({} records)", fw.name, fw.records.len());
            let mut p = Programmer::open(trace)?;
            let mut last = 0;
            p.flash_firmware(
                &fw,
                force,
                &mut |m| println!("{m}"),
                &mut |done, total| {
                    let pct = done * 100 / total;
                    if pct != last {
                        last = pct;
                        eprint!("\r{pct:3}%");
                    }
                },
            )?;
            eprintln!();
            println!("Success: firmware updated. Unplug and replug the servo.");
        }
    }
    Ok(())
}

fn apply_args(settings: &mut Settings, a: &SetArgs) -> Result<()> {
    match settings {
        Settings::Upl(s) => {
            if a.range.is_some() || a.neutral.is_some() || a.damping.is_some() || a.signal.is_some()
                || a.loss.is_some() || a.sensitivity.is_some() || a.soft_start.is_some()
                || a.overload_protection.is_some() || !a.overload_level.is_empty()
            {
                bail!("UPL servos only support --inverted, --power and --pro-ptl");
            }
            if let Some(v) = a.inverted { s.inverted = v }
            if let Some(v) = a.power { s.power = power_from_percent(v)? }
            if let Some(v) = a.pro_ptl {
                if !(0.0..=25.5).contains(&v) { bail!("--pro-ptl must be 0–25.5 s") }
                s.pro_ptl = (v * 10.0).round() as u8;
            }
        }
        Settings::Aas(s) => {
            if a.pro_ptl.is_some() {
                bail!("--pro-ptl only applies to UPL servos");
            }
            if let Some(v) = a.signal {
                s.signal = match v {
                    SignalArg::Std500 => SignalMode::Standard(PulseRange::Us500To2500),
                    SignalArg::Std900 => SignalMode::Standard(PulseRange::Us900To2100),
                    SignalArg::Std1100 => SignalMode::Standard(PulseRange::Us1100To1900),
                    SignalArg::NarrowBand => SignalMode::NarrowBand,
                    SignalArg::Ssr => SignalMode::SanwaSsr,
                };
            }
            if let Some(v) = a.range { s.range = v }
            if let Some(v) = a.neutral { s.neutral = v }
            if let Some(v) = a.power { s.power = power_from_percent(v)? }
            if let Some(v) = a.damping { s.damping = v }
            if let Some(v) = a.sensitivity {
                s.sensitivity = match v {
                    SensArg::UltraHigh => Sensitivity::UltraHigh,
                    SensArg::High => Sensitivity::High,
                    SensArg::Medium => Sensitivity::Medium,
                    SensArg::Low => Sensitivity::Low,
                };
            }
            if let Some(v) = a.inverted { s.inverted = v }
            if let Some(v) = a.soft_start { s.soft_start = v }
            if let Some(v) = a.loss {
                s.loss = match v {
                    LossArg::Release => LossBehavior::Release,
                    LossArg::Hold => LossBehavior::KeepPosition,
                    LossArg::Neutral => LossBehavior::GoNeutral,
                };
            }
            if let Some(v) = a.overload_protection { s.overload_protection = v }
            for &(n, pct, secs) in &a.overload_level {
                if !(29.0..=100.0).contains(&pct) || !(0.0..=10.5).contains(&secs) {
                    bail!("overload stage {n}: power must be 29–100 % and time 0–10.5 s");
                }
                s.overload_levels[n - 1] = OverloadLevel {
                    power: OverloadLevel::power_from_percent(pct),
                    time: OverloadLevel::time_from_seconds(secs),
                };
            }
        }
    }
    Ok(())
}

fn print_state(s: &ServoState) {
    println!("Servo:     {}", s.kind.label());
    println!("Firmware:  {}", s.identity.firmware_version());
    print_block(s.kind, &s.config);
}

fn print_block(kind: ServoKind, c: &ConfigBlock) {
    let (y, m, d) = c.production_date();
    println!("Name:      {}", c.name());
    println!("Produced:  {y}/{m}/{d}");
    match Settings::decode(kind, c) {
        None => println!("(no editable settings for this servo type)"),
        Some(Settings::Upl(s)) => {
            println!();
            println!("Inverted:  {}", s.inverted);
            println!("Power:     {:.1} %", s.power as f64 * 100.0 / 255.0);
            println!("ProPTL:    {:.1} s", s.pro_ptl as f64 * 0.1);
        }
        Some(Settings::Aas(s)) => {
            println!();
            println!("Range:              {}", s.range);
            println!("Neutral:            {}", s.neutral);
            println!("Max power:          {:.1} %", s.power_percent());
            println!("Damping:            {}", s.damping);
            println!("Sensitivity:        {}", s.sensitivity.label());
            println!("Inverted:           {}", s.inverted);
            println!("Soft start:         {}", s.soft_start);
            println!("Signal:             {}", s.signal.label());
            println!("On signal loss:     {}", s.loss.label());
            println!("Overload protection: {}", s.overload_protection);
            if s.overload_protection {
                for (i, l) in s.overload_levels.iter().enumerate() {
                    println!("  Stage {}: {:.1} % after {:.1} s", i + 1, l.power_percent(), l.seconds());
                }
            }
        }
    }
}

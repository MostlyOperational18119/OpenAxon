//! Open-source replacement for the Axon servo programming software.

pub mod config;
pub mod firmware;
pub mod protocol;

use anyhow::{Result, bail};
use config::{ConfigBlock, Identity, ServoKind, Settings};
use protocol::{Programmer, Transport};

/// Everything read from a connected servo.
#[derive(Clone, Debug)]
pub struct ServoState {
    pub identity: Identity,
    pub kind: ServoKind,
    pub config: ConfigBlock,
    pub settings: Option<Settings>,
}

impl<T: Transport> Programmer<T> {
    /// Identify the servo and read its configuration ("Read" button).
    pub fn read_servo(&mut self) -> Result<ServoState> {
        let identity = self.identify()?;
        let Some(kind) = identity.kind() else {
            bail!("unrecognised servo (identify returned {:02X?})", identity.raw);
        };
        let config = self.read_config()?;
        let settings = Settings::decode(kind, &config);
        Ok(ServoState { identity, kind, config, settings })
    }

    /// Read-modify-write the settings ("Write" button). Returns the block written.
    pub fn write_settings(&mut self, settings: &Settings) -> Result<ConfigBlock> {
        let state = self.read_servo()?;
        match (state.kind, settings) {
            (ServoKind::Aas, Settings::Aas(_)) | (ServoKind::Upl, Settings::Upl(_)) => {}
            _ => bail!("these settings are for a different servo type than the one connected"),
        }
        let mut block = state.config;
        settings.apply(&mut block);
        self.write_config(&block)?;
        Ok(block)
    }

    /// Flash firmware, including the original's adapter-mode dance for
    /// servos that can't be identified (e.g. after a failed update).
    pub fn flash_firmware(
        &mut self,
        fw: &firmware::Firmware,
        force: bool,
        log: &mut dyn FnMut(&str),
        progress: firmware::Progress,
    ) -> Result<()> {
        let mut servo_name = self.read_servo().ok().map(|s| s.config.name());
        let mut mode0 = false;
        if servo_name.is_none() && self.info.as_ref().is_some_and(|i| i.product.as_str() > "1.2") {
            self.set_adapter_mode_raw(0)?;
            mode0 = true;
            servo_name = self.read_servo().ok().map(|s| s.config.name());
        }
        let target = firmware::FlashTarget { servo_name, force };
        let result = firmware::flash(self, fw, &target, log, progress);
        if mode0 {
            let _ = self.set_adapter_mode_raw(1);
        }
        result
    }
}

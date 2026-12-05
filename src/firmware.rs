//! `.sfw` firmware files and the bootloader flashing procedure ("Mode" in the
//! original program — this is how servos are switched between modes, e.g.
//! positional vs. continuous rotation).
//!
//! File format: AES-128 with key `"TTTTTTTTTTTTTTTT"`. The first 16 bytes are an
//! ECB-encrypted header `[plain_len: u32 LE, 'x', 'x', ...]`; the rest is
//! AES-CBC with a zero IV. The plaintext is text: a header line holding two
//! hex model bytes and the model name, `$` erase records, and Intel-HEX data
//! records.

use std::thread::sleep;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockCipherDecrypt, KeyInit};
use anyhow::{Context, Result, bail, ensure};

use crate::protocol::{Programmer, Transport, cmd};

const KEY: [u8; 16] = [0x54; 16];
const PACKET: usize = 22;

/// Decrypt an `.sfw` file into its text contents.
pub fn decrypt(data: &[u8]) -> Result<String> {
    ensure!(data.len() >= 16, "file too short to be firmware");
    let cipher = Aes128::new(&KEY.into());

    let mut header: [u8; 16] = data[..16].try_into().unwrap();
    cipher.decrypt_block((&mut header).into());
    ensure!(
        header[4] == b'x' && header[5] == b'x',
        "not a valid Axon firmware file (header check failed)"
    );
    let plain_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    let body = &data[16..];
    ensure!(
        body.len() % 16 == 0 && body.len() >= plain_len,
        "firmware file is truncated or corrupt"
    );

    let mut out = Vec::with_capacity(plain_len);
    let mut iv = [0u8; 16];
    for block in body.chunks_exact(16) {
        if out.len() >= plain_len {
            break;
        }
        let mut b: [u8; 16] = block.try_into().unwrap();
        cipher.decrypt_block((&mut b).into());
        for i in 0..16 {
            b[i] ^= iv[i];
        }
        iv.copy_from_slice(block);
        let take = (plain_len - out.len()).min(16);
        out.extend_from_slice(&b[..take]);
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    /// `$` line: two parameter bytes.
    Erase(u8, u8),
    /// Intel-HEX data record: bytes `LL AAAA 00 DATA...` and its checksum.
    Data { bytes: Vec<u8>, checksum: u8 },
}

#[derive(Clone, Debug)]
pub struct Firmware {
    /// Model bytes that must match what the bootloader reports.
    pub model: (u8, u8),
    /// Model name; must match the servo's stored name (spaces ignored).
    pub name: String,
    /// Records in file order (header line included, as the original does).
    pub records: Vec<Record>,
}

fn hex_byte(s: &str, start: usize) -> Result<u8> {
    let sub = s.get(start..start + 2).with_context(|| format!("line too short: {s:?}"))?;
    u8::from_str_radix(sub, 16).with_context(|| format!("bad hex {sub:?} in {s:?}"))
}

impl Firmware {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&decrypt(&data)?)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let head = *lines.first().context("firmware is empty")?;
        ensure!(head.contains('@'), "firmware header is missing its marker");
        let model = (hex_byte(head, 1)?, hex_byte(head, 3)?);
        let name: String = head.chars().skip(5).take(8).filter(|c| *c != ' ').collect();

        let mut records = Vec::new();
        for line in &lines {
            if line.contains('$') {
                records.push(Record::Erase(hex_byte(line, 1)?, hex_byte(line, 3)?));
            } else if line.contains(':') && line.get(7..9) == Some("00") {
                let n = (line.len() - 1) / 2;
                let bytes = (0..n).map(|j| hex_byte(line, 1 + 2 * j)).collect::<Result<Vec<_>>>()?;
                let ll = bytes[0] as usize;
                ensure!(ll <= 16 && bytes.len() == ll + 5, "unsupported data record {line:?}");
                let sum = bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b));
                ensure!(sum == 0, "checksum error in record {line:?}");
                let checksum = bytes[ll + 4];
                records.push(Record::Data { bytes: bytes[..ll + 4].to_vec(), checksum });
            }
        }
        ensure!(records.iter().any(|r| matches!(r, Record::Data { .. })), "firmware has no data");
        Ok(Firmware { model, name, records })
    }
}

/// Progress callback: (done, total).
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize);

/// What the caller knows about the servo before flashing.
pub struct FlashTarget {
    /// The servo's stored name, if it could be read.
    pub servo_name: Option<String>,
    /// Flash even if the servo's model can't be confirmed.
    pub force: bool,
}

fn random_bytes(buf: &mut [u8]) {
    for b in buf {
        *b = rand::random::<u8>();
    }
}

/// Flash `fw`. Mirrors the original procedure, but validates the file first
/// and always tells the bootloader to exit on failure.
pub fn flash<T: Transport>(
    p: &mut Programmer<T>,
    fw: &Firmware,
    target: &FlashTarget,
    log: &mut dyn FnMut(&str),
    progress: Progress,
) -> Result<()> {
    let name_ok = match &target.servo_name {
        Some(n) if n.replace(' ', "").len() >= 2 => {
            ensure!(
                n.replace(' ', "") == fw.name,
                "firmware is for \"{}\" but this servo is \"{}\" (Error 1031)",
                fw.name,
                n.trim()
            );
            true
        }
        _ => false,
    };
    if !name_ok && !target.force {
        bail!(
            "unable to determine the servo model. This firmware is for \"{}\"; flashing the \
             wrong firmware may damage the servo. Re-run with force to proceed anyway.",
            fw.name
        );
    }

    // Enter the bootloader.
    p.boot_send(cmd::BOOT_ENTER, &[1, 2, 3, 4])?;
    sleep(Duration::from_millis(5));
    let ver = p.boot_recv(6).context("bootloader did not respond (Boot Version: ERROR)")?;
    ensure!(ver[0] == b'V', "bootloader did not respond (Boot Version: ERROR)");
    log(&format!("Boot version: {}", String::from_utf8_lossy(&ver[..4])));
    if ver[3] == b'2' && ver[1] == b'0' {
        bail!("bootloader is too old to update with this tool");
    }

    let result = (|| -> Result<()> {
        ensure!(
            (ver[4], ver[5]) == fw.model,
            "firmware does not match this servo (Error 1030)"
        );

        // Key exchange.
        let mut sent = [0u8; PACKET];
        random_bytes(&mut sent);
        p.boot_send(cmd::BOOT_KEY, &sent)?;
        let reply = p.boot_recv(PACKET).context("key exchange failed (Update-01)")?;
        let key: Vec<u8> = sent.iter().zip(&reply).map(|(a, b)| a ^ b).collect();

        log("Updating… don't remove the device!");
        let total = fw.records.len();
        for (i, rec) in fw.records.iter().enumerate() {
            let mut buf = [0xFFu8; PACKET];
            let expect = match rec {
                Record::Erase(a, b) => {
                    buf[0] = 0x0A;
                    buf[1] = *a;
                    buf[2] = *b;
                    random_bytes(&mut buf[3..]);
                    0x55
                }
                Record::Data { bytes, checksum } => {
                    buf[0] = b':';
                    buf[1..1 + bytes.len()].copy_from_slice(bytes);
                    random_bytes(&mut buf[1 + bytes.len()..]);
                    *checksum
                }
            };
            for (b, k) in buf.iter_mut().zip(&key) {
                *b ^= k;
            }
            p.boot_send(cmd::BOOT_DATA, &buf)?;
            let r = p.boot_recv(1)?;
            if r[0] != expect {
                let what = if matches!(rec, Record::Erase(..)) { "erase" } else { "write" };
                bail!("{what} error: got 0x{:02x} at record {i}", r[0]);
            }
            progress(i + 1, total);
        }
        Ok(())
    })();

    // Exit the bootloader (also on failure, like the original's error path).
    let mut exit = [0xFFu8; PACKET];
    exit[1] = 0x55;
    exit[2] = 0xAA;
    let _ = p.boot_send(cmd::BOOT_EXIT, &exit).and_then(|_| p.boot_recv(1));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockCipherEncrypt;

    fn encrypt(text: &str) -> Vec<u8> {
        let c = Aes128::new(&KEY.into());
        let mut header = [0u8; 16];
        header[..4].copy_from_slice(&(text.len() as u32).to_le_bytes());
        header[4] = b'x';
        header[5] = b'x';
        c.encrypt_block((&mut header).into());
        let mut out = header.to_vec();
        let mut iv = [0u8; 16];
        for chunk in text.as_bytes().chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            for i in 0..16 {
                b[i] ^= iv[i];
            }
            c.encrypt_block((&mut b).into());
            iv = b;
            out.extend_from_slice(&b);
        }
        out
    }

    const SAMPLE: &str = "$0304AXON MAX@\r\n$1020\r\n:0400000001020304F2\r\n:00000001FF\r\n";

    #[test]
    fn decrypt_and_parse() {
        let text = decrypt(&encrypt(SAMPLE)).unwrap();
        assert_eq!(text, SAMPLE);
        let fw = Firmware::parse(&text).unwrap();
        assert_eq!(fw.model, (0x03, 0x04));
        assert_eq!(fw.name, "AXONMAX");
        assert_eq!(fw.records[0], Record::Erase(0x03, 0x04));
        assert_eq!(fw.records[1], Record::Erase(0x10, 0x20));
        assert_eq!(
            fw.records[2],
            Record::Data { bytes: vec![4, 0, 0, 0, 1, 2, 3, 4], checksum: 0xF2 }
        );
        assert_eq!(fw.records.len(), 3);
    }

    #[test]
    fn rejects_garbage() {
        assert!(decrypt(&[0u8; 64]).is_err());
    }
}

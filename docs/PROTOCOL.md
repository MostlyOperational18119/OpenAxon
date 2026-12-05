# Axon programmer protocol

Reverse-engineered from `Axon_Servo_Programming_Software_v1.0.5.exe`, a
C++Builder VCL app that talks to the adapter through JEDI `TJvHidDeviceController`.
Code addresses refer to that binary.

## USB

* HID device **VID `0x0471`, PID `0x13AA`**.
* Every exchange is one 64-byte output report (report ID **4**) and then one
  64-byte input report.

```
request:  [0x04, cmd, addr_hi, addr_lo, len, data[len]...]   (len <= 59)
response: [id, ack, err, ?, ?, data...]
```

Memory-style commands (`0x4047d0` read, `0x404900` write) sleep 25 ms before
each request and split transfers into 59-byte chunks, advancing `addr`.
A read succeeds if `ack != 0 && err == 0`; a write succeeds if `ack != 0`.

| cmd  | dir   | meaning |
|------|-------|---------|
| 0x91 | read  | adapter mode (32 bytes); `data[0] == 1` means normal |
| 0x90 | write | set adapter mode: addr_hi = mode (1 normal, 0 used around firmware updates) |
| 0x8A | read  | servo identity, 4 bytes `[type, v1, v2, v3]`; fails if no servo |
| 0xCD | read  | configuration block, 95 bytes from addr 0 |
| 0xCB | write | configuration block |
| 0x5A | read  | factory reset, 1 byte, `0xAA` = success |
| 0x80–0x83 | boot | firmware update, see below |

### Start-up handshake (`0x404a28`)
Read `0x91`. If `data[0] != 1`, write the same 32 bytes back with `0x90` at
addr `0x0100`, then read `0x91` again and expect `data[0] == 1`.

### Identity
* `type == 3 && v2 == 1` → standard servo ("AAS" page)
* `type == 2 && v2 == 1` → legacy, no settings page
* `type == 4` → "UPL" page
* Firmware version is shown as `V{v1:02X}{v2:02X}{v3:02X}`.

## Configuration block (95 bytes, big-endian u16s)

Writing is read-modify-write: read the block with `0xCD`, patch it, write it back with `0xCB`.
`.svo` files contain just the raw 95 bytes.

| offset | meaning |
|--------|---------|
| 0x00–01, 0x02–03 | pulse-range constants (see below) |
| 0x04, 0x05 | range (1–255), both written with the same value |
| 0x06 | neutral + 0x80 |
| 0x0A–0B | damping (also written to 0x27, 0x29, 0x2B) |
| 0x0C | sensitivity: `(index + 1) << 4`; on read `idx = v>>4 > 1 ? (v>>4) - 1 : 0` (Ultra high, High, Medium, Low) |
| 0x11, 0x12, 0x13 | max power (100–255 = 39–100 %); 0x0F = power − 20 |
| 0x25 | flags: 0x80 overload protection, 0x40 hold on signal loss, 0x20 …go to neutral, 0x10 soft start, 0x08 narrow band, 0x04 Sanwa SSR, 0x02 inverted, 0x01 toggled whenever 0x02 changes |
| 0x26 | bit 0x40: display power from 0x13 and damping from 0x27 instead of 0x12 / 0x0A |
| 0x30, 0x31, 0x32 | production day, month, year − 2000 ("Default" is enabled from 2020/5 on) |
| 0x35/0x36, 0x37/0x38, 0x39/0x3A | overload stages: power (×100/255 %), time (×0.102 s) |
| 0x40–0x47 | model name (`*` = space) |

UPL servos: inversion as above, power at 0x12, ProPTL at 0x36 (×0.1 s).

Pulse-range constants written to 0x00 / 0x02:

| mode | 0x00 | 0x02 |
|------|------|------|
| 500–2500 µs | 0x3BD0 | 0x0BF6 |
| 900–2100 µs | 0x323E | 0x1588 |
| 1100–1900 µs | 0x2D75 | 0x1A51 |
| narrow band 450–1050 µs | 0x191F | 0x0AC4 |
| Sanwa SSR 130–470 µs | 0x0B3E | 0x031C |

On read, standard mode is found by `u16(0x00) × 0.16327`: > 2450 → 500–2500,
> 2005 → 900–2100, otherwise 1100–1900.

The original UI also scales the range value when you switch mode: narrow band
halves it, SSR multiplies it by 1/2.47.

## Firmware (`.sfw`) files

AES-128 (the ElAES implementation), key = 16 × `0x54` (`"TTTTTTTTTTTTTTTT"`):

* bytes 0–15: ECB-encrypted header `[plain_len: u32 LE, 'x', 'x', …]`
* rest: AES-CBC with a zero IV, truncated to `plain_len`

The plaintext is text lines:

* line 0: header. Chars 2–3 and 4–5 are hex model bytes, chars 6–13 are the
  model name, and the line must contain `@`.
* lines containing `$`: erase record, bytes = hex at chars 2–3 and 4–5
* lines containing `:` with record type `00`: Intel-HEX data records

## Bootloader flashing (`imgUPFClick`, `0x4065b0`)

Boot packets are `[0x04, cmd, len, payload…]`; replies are read like memory
reads (data from byte 5).

1. If no servo was identified and the adapter's HID product string is greater
   than `"1.2"`, send raw `[4, 0x90, 0]` first and `[4, 0x90, 1]` at the end.
2. `0x80` with payload `01 02 03 04`; wait 5 ms; read 6 bytes: `'V'` + 3
   version chars + 2 model bytes. A version with `[1] == '0' && [3] == '2'` is
   too old.
3. Key exchange: send 22 random bytes with `0x81`, read 22, key = sent XOR received.
4. Checks: header model bytes == bootloader model bytes (Error 1030), and
   header name == the servo's stored name with spaces removed (Error 1031).
   If the servo's name is unknown, the user has to confirm.
5. For each record, build 22 bytes, XOR them with the key, send with `0x82`, and read 1 byte:
   * erase: `[0x0A, b1, b2, random…]`, expect `0x55`
   * data: `[':', LL, AH, AL, 00, data…, random…]` (checksum not sent), expect the record's checksum
6. `0x83` with `[0xFF, 0x55, 0xAA, …]` to leave the bootloader. This step is sent on errors too.

## Intentional differences in OpenAxon

* When switching between narrow band and SSR, the bit for the other mode is
  cleared. The original left both bits set, so the servo then read back as
  narrow band.
* Overload percentages and times are stored as raw bytes and rounded, which
  avoids drift from the original's single-precision truncation.
* Firmware is fully decrypted and validated (header magic, Intel-HEX
  checksums, record sizes) before the servo is put into the bootloader. If an
  update fails, OpenAxon always sends the bootloader exit command.

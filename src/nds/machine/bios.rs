//! The ARM9 BIOS calls (`swi`), done on the host.

use super::*;

pub(super) fn swi(cpu: *mut Cpu, number: u32) {
    // SAFETY: the running machine. In the arms that run guest code
    // (`interrupt_wait`, `halt`) that call is its last use.
    let machine = unsafe { machine(cpu) };
    machine.record(Event::Swi(number));
    // SAFETY: the running CPU, with no reference to it live.
    let r = unsafe { (*cpu).r };
    match number {
        0x00 => machine.soft_reset(),
        // WaitByLoop: the caller is usually waiting on the ARM7.
        0x03 => machine.arm7_tick(),
        0x04 => interrupt_wait(cpu, r[0] != 0, r[1]),
        0x05 => interrupt_wait(cpu, true, io::IRQ_VBLANK),
        0x06 => halt(cpu),
        0x09 => {
            let (numerator, denominator) = (r[0] as i32, r[1] as i32);
            if denominator == 0 {
                machine.stop("BIOS Div by zero");
            }
            let quotient = numerator.wrapping_div(denominator);
            // SAFETY: the running CPU, borrowed for the results.
            let cpu = unsafe { &mut *cpu };
            cpu.r[0] = quotient as u32;
            cpu.r[1] = numerator.wrapping_rem(denominator) as u32;
            cpu.r[3] = quotient.unsigned_abs();
        }
        0x0B => machine.cpu_set(r[0], r[1], r[2], false),
        0x0C => machine.cpu_set(r[0], r[1], r[2], true),
        // SAFETY: the running CPU, with no reference to it live.
        0x0D => unsafe { (*cpu).r[0] = r[0].isqrt() },
        0x0E => {
            let mut crc = r[0] & 0xFFFF;
            for index in 0..r[2] {
                crc ^= machine.read8(r[1] + index);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xA001
                    } else {
                        crc >> 1
                    };
                }
            }
            // SAFETY: the running CPU, with no reference to it live.
            unsafe { (*cpu).r[0] = crc };
        }
        // SAFETY: the running CPU, with no reference to it live.
        0x0F => unsafe { (*cpu).r[0] = 0 },
        0x11 | 0x12 => machine.lz77(r[0], r[1]),
        0x14 | 0x15 => machine.run_length(r[0], r[1]),
        _ => machine.stop(&format!("unimplemented BIOS call 0x{number:02X}")),
    }
}

impl Machine {
    fn cpu_set(&mut self, source: u32, destination: u32, control: u32, fast: bool) {
        let fill = control & (1 << 24) != 0;
        let words = fast || control & (1 << 26) != 0;
        let mut count = control & 0x1F_FFFF;
        if fast {
            count = count.div_ceil(8) * 8;
        }
        let unit: u32 = if words { 4 } else { 2 };
        let fill_value = if words {
            self.read32(source)
        } else {
            self.read16(source)
        };
        for index in 0..count {
            let from = source + if fill { 0 } else { index * unit };
            let to = destination + index * unit;
            if words {
                let value = if fill { fill_value } else { self.read32(from) };
                self.write32(to, value);
            } else {
                let value = if fill { fill_value } else { self.read16(from) };
                self.write16(to, value);
            }
        }
    }

    fn lz77(&mut self, mut source: u32, destination: u32) {
        let header = self.read32(source);
        let size = header >> 8;
        source += 4;
        let mut written = 0;
        while written < size {
            let flags = self.read8(source);
            source += 1;
            for bit in (0..8).rev() {
                if written >= size {
                    break;
                }
                if flags & (1 << bit) == 0 {
                    let byte = self.read8(source);
                    source += 1;
                    self.write8(destination + written, byte);
                    written += 1;
                } else {
                    let (high, low) = (self.read8(source), self.read8(source + 1));
                    source += 2;
                    let length = (high >> 4) + 3;
                    let distance = (((high & 0xF) << 8) | low) + 1;
                    for _ in 0..length {
                        if written >= size {
                            break;
                        }
                        let byte = self.read8(destination + written - distance);
                        self.write8(destination + written, byte);
                        written += 1;
                    }
                }
            }
        }
    }

    fn run_length(&mut self, mut source: u32, destination: u32) {
        let header = self.read32(source);
        let size = header >> 8;
        source += 4;
        let mut written = 0;
        while written < size {
            let flag = self.read8(source);
            source += 1;
            if flag & 0x80 != 0 {
                let byte = self.read8(source);
                source += 1;
                for _ in 0..(flag & 0x7F) + 3 {
                    self.write8(destination + written, byte);
                    written += 1;
                }
            } else {
                for _ in 0..(flag & 0x7F) + 1 {
                    let byte = self.read8(source);
                    source += 1;
                    self.write8(destination + written, byte);
                    written += 1;
                }
            }
        }
    }
}

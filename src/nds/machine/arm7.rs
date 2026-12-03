//! The ARM7 stand-in: the ARM7 runs no code here; its side of the IPC
//! FIFO protocol, the boot handshake, the firmware, the real-time clock,
//! the touch panel, the card backup and the sound driver are answered
//! from the host.

use super::*;

const PXI_TAG_PM: u32 = 8;
const PXI_TAG_TOUCHPANEL: u32 = 6;
const PXI_TAG_SOUND: u32 = 7;
const PXI_TAG_NVRAM: u32 = 4;
const PXI_TAG_RTC: u32 = 5;
/// Where the ARM7 leaves the RTC date and time (BCD) for the SDK.
const RTC_DATE: u32 = 0x027F_FDE8;
const RTC_TIME: u32 = 0x027F_FDEC;
/// Card backup requests travel on the FS tag.
const PXI_TAG_FS: u32 = 11;
const PXI_TAG_OS: u32 = 12;
/// Shared-RAM words of the ARM9/ARM7 boot handshake.
const ARM7_BOOT_COUNTER: u32 = 0x027F_FC26;
const ARM7_BOOT_PROGRESS: u32 = 0x027F_FC28;
const ARM7_INIT_SYNC: u32 = 0x027F_FFF0;
/// Bit mask of PXI FIFO tags the ARM7 has registered handlers for.
const ARM7_PXI_READY: u32 = 0x027F_FF8C;
/// The latest touch sample, where the ARM7 leaves it.
const TOUCH_SAMPLE: u32 = 0x027F_FFAA;
/// Touch panel command: take one sample now.
const TP_SAMPLING: u32 = 0;

/// The ARM7 stand-in's side of the IPC protocol, between messages.
pub(super) struct Arm7 {
    /// Command of the PM packet being received.
    pm_command: u32,
    /// Command of the touch panel packet being received.
    tp_command: u32,
    /// Firmware flash packet being received.
    nvram_command: u32,
    nvram_bytes: Vec<u8>,
    /// The shared card backup command block, set by the INIT request.
    backup_block: u32,
    backup_expects_block: bool,
    /// The IPCSYNC output nibble.
    sync_output: u32,
    /// Progress through the shared-RAM init handshake at 0x027FFFF0.
    init_phase: u8,
}

impl Arm7 {
    pub(super) fn new() -> Self {
        Self {
            pm_command: 0,
            tp_command: 0,
            nvram_command: 0,
            nvram_bytes: Vec::new(),
            backup_block: 0,
            backup_expects_block: false,
            sync_output: 7,
            init_phase: 0,
        }
    }
}

impl Machine {
    /// The ARM7 is not run; answer the handshakes the ARM9 SDK expects.
    pub(super) fn arm7_sync(&mut self, value: u32) {
        // PXI start-up handshake: the ARM9 echoes the ARM7's IPCSYNC output,
        // and the ARM7 counts down each time it sees its value echoed. The
        // ARM9 is done after several changes once the value reaches 0.
        if value == self.arm7.sync_output {
            self.arm7.sync_output = (self.arm7.sync_output + 15) & 0xF;
        }
        self.io.set_sync_input(self.arm7.sync_output);
    }

    pub(super) fn arm7_fifo(&mut self, word: u32) {
        let lr = self.cpu().r[14];
        self.fifo_sent.push((word, lr));
        let tag = word & 0x1F;
        let data = word >> 6;
        match tag {
            PXI_TAG_OS if crate::runtime::reset::is_reset_command(data) => self.soft_reset(),
            PXI_TAG_PM => {
                // Power management packets: bit 25 marks the first word
                // (command in bits 8-14), bit 24 the last. The ARM7 answers
                // with the command and a result byte, 0 for success.
                if data & (1 << 25) != 0 {
                    self.arm7.pm_command = (data >> 8) & 0x7F;
                }
                if data & (1 << 24) != 0 {
                    self.arm7_reply(PXI_TAG_PM, self.arm7.pm_command << 8, false);
                }
            }
            PXI_TAG_FS => self.card_backup_message(data),
            PXI_TAG_SOUND => self.sound_message(data),
            PXI_TAG_TOUCHPANEL => {
                // Touch panel packets are framed like PM's; commands are
                // answered with the command and result 0. A sampling
                // request leaves the current sample in shared RAM first.
                if data & (1 << 25) != 0 {
                    self.arm7.tp_command = (data >> 8) & 0x7F;
                }
                if data & (1 << 24) != 0 {
                    if self.arm7.tp_command == TP_SAMPLING {
                        let sample = self
                            .options
                            .input
                            .as_ref()
                            .map_or(0, |input| input.touch_sample());
                        self.write16(TOUCH_SAMPLE, sample & 0xFFFF);
                        self.write16(TOUCH_SAMPLE + 2, sample >> 16);
                    }
                    // Replies are framed as one-word packets (first and last
                    // bits set); the callback ignores them otherwise.
                    let reply = (1 << 25) | (1 << 24) | (self.arm7.tp_command << 8);
                    self.arm7_reply(PXI_TAG_TOUCHPANEL, reply, false);
                }
            }
            PXI_TAG_RTC => {
                // RTC commands are single words; the ARM7 refreshes the
                // date and time in shared RAM and answers with the command
                // and result 0.
                self.write_rtc_time();
                let command = (data >> 8) & 0x7F;
                self.arm7_reply(PXI_TAG_RTC, command << 8, false);
            }
            PXI_TAG_NVRAM => {
                // Firmware flash packets: bit 25 marks the first word (command
                // in bits 8-15, then one argument byte), later words carry two
                // bytes each, and bit 24 marks the last word.
                if data & (1 << 25) != 0 {
                    self.arm7.nvram_command = (data >> 8) & 0xFF;
                    self.arm7.nvram_bytes = vec![data as u8];
                } else {
                    self.arm7.nvram_bytes.push((data >> 8) as u8);
                    self.arm7.nvram_bytes.push(data as u8);
                }
                if data & (1 << 24) != 0 {
                    self.nvram_request();
                }
            }
            _ => {}
        }
    }

    pub(super) fn soft_reset(&mut self) -> ! {
        if !self.backup.data.is_empty()
            && let Err(error) = self.backup.flush()
        {
            self.stop(&error);
        }
        if let Err(error) = self.firmware.flush() {
            self.stop(&error);
        }
        std::process::exit(crate::runtime::reset::RESET_EXIT_CODE);
    }

    /// Run a complete firmware flash request against the firmware image.
    fn nvram_request(&mut self) {
        let bytes = std::mem::take(&mut self.arm7.nvram_bytes);
        let command = self.arm7.nvram_command;
        let field = |range: std::ops::Range<usize>| {
            bytes.get(range).map(|slice| {
                slice
                    .iter()
                    .fold(0_u32, |value, byte| (value << 8) | u32::from(*byte))
            })
        };
        // Transfers: a 24-bit flash address, the size (4 bytes for reads,
        // 2 for writes), then the 32-bit address of the ARM9 buffer.
        let transfer = || {
            let size = 3..bytes.len().checked_sub(4)?;
            Some((
                field(0..3)?,
                field(size)?,
                field(bytes.len() - 4..bytes.len())?,
            ))
        };
        match command {
            firmware::READ | firmware::FAST_READ => {
                let Some((address, size, destination)) = transfer() else {
                    self.stop(&format!("short firmware read request {bytes:02X?}"));
                };
                for (offset, index) in self.firmware.range(address, size).enumerate() {
                    let byte = self.firmware.data[index];
                    self.write8(destination + offset as u32, u32::from(byte));
                }
            }
            firmware::PAGE_WRITE | firmware::PAGE_PROGRAM => {
                let Some((address, size, source)) = transfer() else {
                    self.stop(&format!("short firmware write request {bytes:02X?}"));
                };
                for (offset, index) in self.firmware.range(address, size).enumerate() {
                    let byte = self.read8(source + offset as u32) as u8;
                    let cell = &mut self.firmware.data[index];
                    // Programming can only clear bits; a page write erases
                    // first.
                    *cell = if command == firmware::PAGE_PROGRAM {
                        *cell & byte
                    } else {
                        byte
                    };
                }
                self.flush_firmware();
            }
            firmware::PAGE_ERASE | firmware::SECTOR_ERASE => {
                let address = field(0..3).unwrap_or(0);
                self.firmware
                    .erase(address, command == firmware::SECTOR_ERASE);
                self.flush_firmware();
            }
            // The status register: never busy, writes enabled.
            firmware::READ_STATUS => {
                let destination = field(0..4).unwrap_or(0);
                if destination != 0 {
                    self.write8(destination, 0x02);
                }
            }
            firmware::WRITE_ENABLE | firmware::WRITE_DISABLE => {}
            _ => self.record(Event::Unhandled {
                tag: PXI_TAG_NVRAM,
                command,
            }),
        }
        self.arm7_reply(PXI_TAG_NVRAM, command << 8, false);
    }

    fn flush_firmware(&mut self) {
        if let Err(error) = self.firmware.flush() {
            self.stop(&error);
        }
    }

    /// Write the host's local date and time where the SDK reads the RTC.
    fn write_rtc_time(&mut self) {
        let bcd = |value: u32| ((value / 10) << 4) | (value % 10);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let days = now / 86_400;
        let seconds = (now % 86_400) as u32;
        let (year, month, day) = civil_from_days(days as i64);
        let date = bcd((year % 100) as u32) | (bcd(month) << 8) | (bcd(day) << 16);
        let time = bcd(seconds / 3600) | (bcd(seconds / 60 % 60) << 8) | (bcd(seconds % 60) << 16);
        self.write32(RTC_DATE, date);
        self.write32(RTC_TIME, time);
    }

    /// The sound driver: the ARM9 sends linked lists of commands
    /// (`SNDCommand`: next, id, four arguments) and waits for the ARM7 to
    /// count each finished list in `SNDSharedWork::finishCommandTag`; word
    /// 0 wakes the driver. Lists are carried out as they arrive.
    fn sound_message(&mut self, data: u32) {
        self.sound.driver.message(&mut self.memory.main, data);
        self.send_sound_alarms();
    }

    /// Run sound up to the current frame and hand the samples to the host.
    /// Fast-forwarding, sound runs for the real time that passed instead,
    /// so that it keeps its normal speed.
    pub(super) fn advance_sound(&mut self, fast: Option<Step>) {
        let frames = self.io.frame.saturating_sub(self.sound_frame);
        self.sound_frame = self.io.frame;
        if let Some(step) = fast {
            let samples = self.sound.advance(&mut self.memory.main, step.sound_cycles);
            if let Some(audio) = &self.options.audio {
                audio.push(samples);
            }
            self.send_sound_alarms();
            return;
        }
        // After a long stall (several frames at once) only the last few are
        // queued; the rest would arrive too late to be heard.
        for frame in 0..frames {
            let samples = self
                .sound
                .advance(&mut self.memory.main, io::CYCLES_PER_FRAME);
            if frames - frame <= 4
                && let Some(audio) = &self.options.audio
            {
                audio.push(samples);
            }
        }
        self.send_sound_alarms();
    }

    /// Sound alarms notify the ARM9 with their index and id.
    fn send_sound_alarms(&mut self) {
        for word in std::mem::take(&mut self.sound.driver.outbox) {
            self.io.push_from_arm7((word << 6) | PXI_TAG_SOUND);
        }
    }

    /// Card backup (save memory) requests, which the ARM7 serves over SPI.
    /// The ARM9 sends a command number; INIT is followed by the address of
    /// the shared command block, whose first word receives the result.
    fn card_backup_message(&mut self, data: u32) {
        if self.arm7.backup_expects_block {
            self.arm7.backup_expects_block = false;
            self.arm7.backup_block = data;
            let size = self.read32(data + backup::ARG_TOTAL_SIZE);
            self.backup.ensure_size(size as usize);
            self.finish_backup_command(backup::REQ_INIT, backup::RESULT_SUCCESS);
            return;
        }
        if data == backup::REQ_INIT {
            self.arm7.backup_expects_block = true;
            return;
        }
        let result = self.run_backup_command(data);
        self.finish_backup_command(data, result);
    }

    fn run_backup_command(&mut self, command: u32) -> u32 {
        let block = self.arm7.backup_block;
        let source = self.read32(block + backup::ARG_SOURCE);
        let destination = self.read32(block + backup::ARG_DESTINATION);
        let length = self.read32(block + backup::ARG_LENGTH);
        let mut changed = false;
        let result = match command {
            backup::REQ_IDENTIFY => backup::RESULT_SUCCESS,
            backup::REQ_READ_ID => {
                // A Macronix FLASH ID; games only check that reads work.
                self.write32(block + backup::ARG_ID, 0x0013_20C2);
                backup::RESULT_SUCCESS
            }
            backup::REQ_READ_BACKUP => match self.backup.range(source, length) {
                Some(range) => {
                    let bytes = self.backup.data[range].to_vec();
                    for (index, byte) in bytes.into_iter().enumerate() {
                        self.write8(destination + index as u32, u32::from(byte));
                    }
                    backup::RESULT_SUCCESS
                }
                None => backup::RESULT_FAILURE,
            },
            backup::REQ_WRITE_BACKUP | backup::REQ_PROGRAM_BACKUP => {
                match self.backup.range(destination, length) {
                    Some(range) => {
                        let program = command == backup::REQ_PROGRAM_BACKUP;
                        for (index, offset) in range.enumerate() {
                            let byte = self.read8(source + index as u32) as u8;
                            let slot = &mut self.backup.data[offset];
                            // Programming FLASH can only clear bits.
                            *slot = if program { *slot & byte } else { byte };
                        }
                        changed = true;
                        backup::RESULT_SUCCESS
                    }
                    None => backup::RESULT_FAILURE,
                }
            }
            backup::REQ_VERIFY_BACKUP => match self.backup.range(destination, length) {
                Some(range) => {
                    let matches = range.enumerate().all(|(index, offset)| {
                        self.read8(source + index as u32) as u8 == self.backup.data[offset]
                    });
                    if matches {
                        backup::RESULT_SUCCESS
                    } else {
                        backup::RESULT_FAILURE
                    }
                }
                None => backup::RESULT_FAILURE,
            },
            backup::REQ_ERASE_PAGE_BACKUP
            | backup::REQ_ERASE_SECTOR_BACKUP
            | backup::REQ_ERASE_SUBSECTOR_BACKUP => {
                changed = true;
                if self.backup.erase(destination, length) {
                    backup::RESULT_SUCCESS
                } else {
                    backup::RESULT_FAILURE
                }
            }
            backup::REQ_ERASE_CHIP_BACKUP => {
                changed = true;
                self.backup.data.fill(0xFF);
                backup::RESULT_SUCCESS
            }
            _ => {
                let words: Vec<String> = (0..8)
                    .map(|index| format!("{:08X}", self.read32(block + 4 * index)))
                    .collect();
                self.stop(&format!(
                    "unhandled card backup command {command} (block 0x{block:08X}: {})",
                    words.join(" ")
                ));
            }
        };
        self.record(Event::Backup {
            command,
            offset: if command == backup::REQ_READ_BACKUP {
                source
            } else {
                destination
            },
            length,
            result,
        });
        if changed && result == backup::RESULT_SUCCESS {
            if let Err(error) = self.backup.flush() {
                self.stop(&error);
            }
            if let Some(history) = &mut self.backup.history {
                history.changed(self.io.frame);
            }
        }
        result
    }

    fn finish_backup_command(&mut self, command: u32, result: u32) {
        self.write32(self.arm7.backup_block + backup::ARG_RESULT, result);
        self.arm7_reply(PXI_TAG_FS, command, true);
    }

    /// Queue a PXI message from the ARM7 to the ARM9.
    fn arm7_reply(&mut self, tag: u32, data: u32, flag: bool) {
        self.fifo_replies.push((tag, data));
        let flag = if flag { 0x20 } else { 0 };
        self.io.push_from_arm7((data << 6) | flag | tag);
    }

    /// Let the ARM7 make progress while the ARM9 waits on it. At boot, the
    /// two CPUs count up halfwords in shared RAM until each sees the other
    /// move, and the ARM9 then waits for the ARM7's boot progress word.
    pub(in crate::nds) fn arm7_tick(&mut self) {
        let counter = Memory::main_offset(ARM7_BOOT_COUNTER);
        let main = &mut self.memory.main;
        let value = u16::from_le_bytes([main[counter], main[counter + 1]]).wrapping_add(1);
        main[counter..counter + 2].copy_from_slice(&value.to_le_bytes());
        // The stand-in has a handler registered for every PXI service.
        let ready = Memory::main_offset(ARM7_PXI_READY);
        main[ready..ready + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let progress = Memory::main_offset(ARM7_BOOT_PROGRESS);
        if main[progress] < 4 {
            main[progress] = 4;
        }
        // Init handshake in four bytes: message, echo, done, acknowledge.
        // First the ARM9 sends and the ARM7 echoes and sets done; then the
        // roles swap until the ARM9's echoes add up, and the ARM7 acks.
        let init = Memory::main_offset(ARM7_INIT_SYNC);
        let [message, echo, done, ack] =
            [main[init], main[init + 1], main[init + 2], main[init + 3]];
        match self.arm7.init_phase {
            0 if ack == 1 => {
                // Roles swap; the done flag is now the ARM9's to set.
                main[init + 2] = 0;
                self.arm7.init_phase = 1;
            }
            0 if message & 0x80 != 0 => {
                main[init + 1] = message;
                main[init + 2] = 1;
            }
            1 if done == 1 => {
                main[init + 3] = 1;
                self.arm7.init_phase = 2;
            }
            1 if echo == message => main[init] = 0x80 | (message.wrapping_add(1) & 0xF),
            _ => {}
        }
    }
}

/// (year, month, day) for days since 1970-01-01 (Howard Hinnant's
/// civil-from-days algorithm). The date is UTC, which is close enough for
/// the game's clock.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

//! Stopping the game with a report of what it was doing.

use super::*;

/// Runs of IPC messages kept for reports.
const RUN_HISTORY: usize = 400;

impl Machine {
    /// Report the machine state and exit with [`STOP_EXIT_CODE`]: the game
    /// hit something the runtime cannot continue from.
    pub fn stop(&mut self, reason: &str) -> ! {
        self.report_and_exit(reason, STOP_EXIT_CODE)
    }

    /// Report the machine state and exit successfully: the run reached what
    /// it was asked to (a frame count, a stop file).
    pub fn finish(&mut self, reason: &str) -> ! {
        self.report_and_exit(reason, 0)
    }

    fn report_and_exit(&mut self, reason: &str, code: i32) -> ! {
        let mut report = String::new();
        let _ = writeln!(report, "\n=== stopped: {reason}");
        let mode = self.banks.mode;
        let calls = self.calls;
        let frame = self.io.frame;
        let _ = writeln!(
            report,
            "3D: {} buffer swaps, {} polygons submitted (at most {} in one list), peak {} polygons / {} vertices kept, {} lists overflowed",
            self.io.geometry.swaps,
            self.io.geometry.submitted_polygons,
            self.io.geometry.peak_submitted,
            self.io.geometry.peak_polygons,
            self.io.geometry.peak_vertices,
            self.io.geometry.overflowed_lists
        );
        let _ = writeln!(report, "{}", self.timing.describe());
        let cpu = self.cpu();
        let _ = writeln!(
            report,
            "frame {frame}, {calls} runtime calls, mode 0x{mode:02X}, flags nzcv={}{}{}{}",
            cpu.n, cpu.z, cpu.c, cpu.v
        );
        for (index, value) in cpu.r.iter().enumerate() {
            let _ = write!(report, "r{index}={value:08X} ");
            if index % 8 == 7 {
                report.push('\n');
            }
        }
        report.push_str("recent events (oldest first):\n");
        for event in &self.events {
            let _ = writeln!(report, "  {}", describe(event));
        }
        report.push_str(
            "recent calls, jumps and interpreter entries (oldest first):
",
        );
        for event in &self.control {
            let _ = writeln!(report, "  {}", describe(event));
        }
        report.push_str("recent IPC FIFO messages sent to the ARM7 (oldest first):\n");
        for ((word, lr), count) in self.fifo_sent.iter() {
            let _ = writeln!(
                report,
                "  tag {:2} ({}) data 0x{:07X}{} (lr 0x{lr:08X}){}",
                word & 0x1F,
                pxi_tag_name(word & 0x1F),
                word >> 6,
                if word & 0x20 != 0 {
                    " (error flag)"
                } else {
                    ""
                },
                repeated(count)
            );
        }
        report.push_str("recent IPC FIFO replies from the ARM7 stand-in (oldest first):\n");
        for ((tag, data), count) in self.fifo_replies.iter() {
            let _ = writeln!(
                report,
                "  tag {tag:2} ({}) data 0x{data:07X}{}",
                pxi_tag_name(tag),
                repeated(count)
            );
        }
        let counts = self.sound.driver.command_counts;
        let _ = writeln!(
            report,
            "sound: players active 0x{:04X}, commands {}",
            self.sound.driver.active_players(),
            counts
                .iter()
                .enumerate()
                .filter(|(_, count)| **count > 0)
                .map(|(id, count)| format!("{id:02X}x{count}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        report.push_str("I/O registers touched (address: reads/writes):\n");
        for (address, access) in self.io.touched.iter() {
            let _ = writeln!(
                report,
                "  0x{address:08X}: {}/{}",
                access.reads, access.writes
            );
        }
        // The running thread's call chain, from its system-mode stack.
        let sp = {
            let cpu = unsafe { &*self.cpu };
            self.banks.banked_sp(cpu, crate::nds::cpu::MODE_SYSTEM)
        };
        let chain: Vec<String> = (0..128)
            .map(|slot| self.read32(sp.wrapping_add(4 * slot)))
            .filter(|&word| (0x0200_4000..0x0230_0000).contains(&word))
            .take(20)
            .map(|word| format!("{word:08X}"))
            .collect();
        let _ = writeln!(
            report,
            "running thread (sp 0x{sp:08X}) stack code pointers: {}",
            chain.join(" ")
        );
        let mut modules: Vec<(u16, u32)> = self
            .overlays
            .iter()
            .map(|(&id, (base, _))| (id, *base))
            .collect();
        modules.sort_unstable();
        let mut bases: Vec<u32> = modules.iter().map(|&(_, base)| base).collect();
        bases.sort_unstable();
        bases.dedup();
        let mut resident: Vec<(u16, u32)> = Vec::new();
        for base in bases {
            let mut at_base: Vec<u16> = modules
                .iter()
                .filter(|&&(id, other)| other == base && self.overlay_loaded(id, base))
                .map(|&(id, _)| id)
                .collect();
            self.narrow_overlays(&mut at_base, base);
            resident.extend(at_base.into_iter().map(|id| (id, base)));
        }
        resident.sort_unstable();
        let loaded: Vec<String> = resident
            .into_iter()
            .map(|(id, base)| format!("ov{id:03} at 0x{base:08X}"))
            .collect();
        let _ = writeln!(report, "overlays in RAM: {}", loaded.join(", "));
        report.push_str("parked guest threads:\n");
        for line in crate::nds::threads::describe(&mut |address| self.read32(address)) {
            let _ = writeln!(report, "  {line}");
        }
        // GEN5_DUMP=address:length[,address:length...] dumps memory words.
        for &(start, length) in &crate::env::get().dump {
            let _ = writeln!(report, "memory 0x{start:08X}:");
            for row in (0..length).step_by(16) {
                let _ = write!(report, "  {:08X}:", start + row);
                for word in (row..(row + 16).min(length)).step_by(4) {
                    let value = self.read32(start + word);
                    let _ = write!(report, " {value:08X}");
                }
                report.push('\n');
            }
        }
        print!("{report}");
        std::process::exit(code);
    }
}

/// The latest runs of equal items, oldest first, for reports. Repeats only
/// count up, and the oldest run is dropped past `RUN_HISTORY` runs, so a
/// long session does not keep every message it ever sent.
#[derive(Default)]
pub(super) struct Runs<T> {
    runs: VecDeque<(T, usize)>,
}

impl<T: Copy + PartialEq> Runs<T> {
    pub(super) fn push(&mut self, item: T) {
        match self.runs.back_mut() {
            Some((last, count)) if *last == item => *count += 1,
            _ => {
                if self.runs.len() == RUN_HISTORY {
                    self.runs.pop_front();
                }
                self.runs.push_back((item, 1));
            }
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (T, usize)> + '_ {
        self.runs.iter().copied()
    }
}

fn repeated(count: usize) -> String {
    if count > 1 {
        format!(" x{count}")
    } else {
        String::new()
    }
}

/// NitroSDK PXI FIFO tags.
fn pxi_tag_name(tag: u32) -> &'static str {
    match tag {
        0 => "EX",
        1 => "USER_0",
        2 => "USER_1",
        3 => "SYSTEM",
        4 => "NVRAM",
        5 => "RTC",
        6 => "TOUCHPANEL",
        7 => "SOUND",
        8 => "PM",
        9 => "MIC",
        10 => "WM",
        11 => "FS",
        12 => "OS",
        13 => "CTRDG",
        14 => "CARD",
        15 => "WVR",
        16 => "CTRDG_Ex",
        17 => "CTRDG_PHI",
        _ => "?",
    }
}

fn describe(event: &Event) -> String {
    match *event {
        Event::Call { target, lr } => format!("call 0x{target:08X} (lr 0x{lr:08X})"),
        Event::Jump { target, from } => format!("jump 0x{target:08X} from 0x{from:08X}"),
        Event::Swi(number) => format!("swi 0x{number:02X}"),
        Event::Irq(flags) => format!("irq flags 0x{flags:08X}"),
        Event::Read { address, value } => format!("read  0x{address:08X} = 0x{value:X}"),
        Event::Write { address, value } => format!("write 0x{address:08X} = 0x{value:X}"),
        Event::Cp15 {
            crn,
            crm,
            opc2,
            value,
        } => format!("cp15 c{crn},c{crm},{opc2} = 0x{value:08X}"),
        Event::Psr { value, fields } => format!("msr fields {fields:X} = 0x{value:08X}"),
        Event::FifoSend(word) => format!("ipc fifo send 0x{word:08X}"),
        Event::Unhandled { tag, command } => format!(
            "ARM7 stand-in acknowledged {} command 0x{command:02X} without action",
            pxi_tag_name(tag)
        ),
        Event::Backup {
            command,
            offset,
            length,
            result,
        } => format!(
            "card backup command {command} at 0x{offset:X} length 0x{length:X}: result {result}"
        ),
        Event::StackMismatch {
            function,
            entry_sp,
            sp,
        } => format!(
            "function 0x{function:08X} returned with sp 0x{sp:08X} (called with 0x{entry_sp:08X})"
        ),
        Event::Interpret { target, lr } => {
            format!("interpret 0x{target:08X} (lr 0x{lr:08X})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_count_repeats_and_keep_only_the_latest() {
        let mut runs = Runs::default();
        for item in [1, 1, 2, 2, 2, 1] {
            runs.push(item);
        }
        assert_eq!(runs.iter().collect::<Vec<_>>(), [(1, 2), (2, 3), (1, 1)]);

        let mut runs = Runs::default();
        for item in 0..RUN_HISTORY + 10 {
            runs.push(item);
            runs.push(item);
        }
        let kept: Vec<_> = runs.iter().collect();
        assert_eq!(kept.len(), RUN_HISTORY);
        assert_eq!(kept[0], (10, 2));
        assert_eq!(kept[RUN_HISTORY - 1], (RUN_HISTORY + 9, 2));
    }
}

//! The callbacks generated code makes into the runtime (`Gen5Host`).
//!
//! Generated code passes the running CPU and holds no borrows of its own,
//! so each callback may borrow the machine and the CPU, as long as it
//! follows the aliasing rules in `machine`'s docs.

use super::bios::swi;
use super::*;

pub(super) extern "C" fn host_read8(cpu: *mut Cpu, address: u32) -> u32 {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.read_slow(address, 1)
}
pub(super) extern "C" fn host_read16(cpu: *mut Cpu, address: u32) -> u32 {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.read_slow(address, 2)
}
pub(super) extern "C" fn host_read32(cpu: *mut Cpu, address: u32) -> u32 {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.read_slow(address, 4)
}
pub(super) extern "C" fn host_write8(cpu: *mut Cpu, address: u32, value: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.write_slow(address, 1, value & 0xFF);
    interrupt_if_enabled(cpu);
}
pub(super) extern "C" fn host_write16(cpu: *mut Cpu, address: u32, value: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.write_slow(address, 2, value & 0xFFFF);
    interrupt_if_enabled(cpu);
}
pub(super) extern "C" fn host_write32(cpu: *mut Cpu, address: u32, value: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.write_slow(address, 4, value);
    interrupt_if_enabled(cpu);
}

pub(super) extern "C" fn host_call(cpu: *mut Cpu, target: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let lr = unsafe { (*cpu).r[14] };
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    machine.record(Event::Call { target, lr });
    machine.tick();
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let sp = unsafe { (*cpu).r[13] };
    if machine.sp_limit.is_some_and(|limit| sp > limit) && machine.banks.mode == MODE_SYSTEM {
        machine.stop(&format!("system-mode sp 0x{sp:08X} above GEN5_SP_LIMIT"));
    }
    call_target(cpu, target);
}

pub(super) extern "C" fn host_jump(cpu: *mut Cpu, target: u32, from: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.record(Event::Jump { target, from });
    // A jump into the middle of a function is interpreted until it returns.
    call_any(cpu, target);
}

pub(in crate::nds) extern "C" fn host_swi(cpu: *mut Cpu, comment: u32, thumb: u32) {
    let number = if thumb != 0 {
        comment & 0xFF
    } else {
        (comment >> 16) & 0xFF
    };
    swi(cpu, number);
}

pub(in crate::nds) extern "C" fn host_mcr(
    cpu: *mut Cpu,
    cp: u32,
    _opc1: u32,
    crn: u32,
    crm: u32,
    opc2: u32,
    value: u32,
) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    if cp != 15 {
        machine.stop(&format!("MCR to coprocessor {cp}"));
    }
    if machine.mcr(crn, crm, opc2, value) {
        halt(cpu);
    }
}

pub(in crate::nds) extern "C" fn host_mrc(
    cpu: *mut Cpu,
    _cp: u32,
    _opc1: u32,
    crn: u32,
    crm: u32,
    opc2: u32,
) -> u32 {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.mrc(crn, crm, opc2)
}

pub(in crate::nds) extern "C" fn host_read_psr(cpu: *mut Cpu, spsr: u32) -> u32 {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    if spsr != 0 {
        machine.banks.spsr()
    } else {
        // SAFETY: a callback's CPU is the running one (see the module docs).
        machine.banks.cpsr(unsafe { &*cpu })
    }
}

pub(in crate::nds) extern "C" fn host_write_psr(cpu: *mut Cpu, spsr: u32, fields: u32, value: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    machine.record(Event::Psr { value, fields });
    machine.tick();
    if spsr != 0 {
        machine.banks.set_spsr(value, fields);
    } else {
        // SAFETY: a callback's CPU is the running one (see the module docs).
        machine.banks.set_cpsr(unsafe { &mut *cpu }, value, fields);
        interrupt_if_enabled(cpu);
    }
}

/// Take a pending interrupt now if the CPU accepts interrupts. Called where
/// the game re-enables them, which is where hardware would take one.
///
/// An interrupt raised while the handler ran is taken as soon as it
/// returns, as on hardware. NitroSDK's MI_SendGXCommandAsync relies on
/// this: each geometry FIFO interrupt sends one 112-word block, and the
/// FIFO asks again at once. Left for later, every block would wait for the
/// waiting loop to use up its branch budget.
fn interrupt_if_enabled(cpu: *mut Cpu) {
    for _ in 0..CHAINED_INTERRUPTS {
        // SAFETY: a callback's CPU is the running one (see the module docs).
        let machine = unsafe { machine(cpu) };
        if machine.banks.irq_disabled || machine.io.pending() == 0 || !deliver_interrupts(cpu) {
            return;
        }
    }
}

/// At most this many interrupts are taken back to back before the
/// interrupted code runs again, in case a level-triggered source is never
/// acknowledged.
const CHAINED_INTERRUPTS: usize = 256;

/// A loop ran out of budget: let time pass, let the ARM7 act, and take a
/// pending interrupt.
pub(super) extern "C" fn host_tick(cpu: *mut Cpu) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { (*cpu).budget = LOOP_BUDGET };
    machine.arm7_tick();
    machine.tick();
    interrupt_if_enabled(cpu);
}

/// A generated function returned with sp moved. With GEN5_CHECK_SP set this
/// stops with a report; otherwise it is only recorded.
pub(super) extern "C" fn host_stack_mismatch(cpu: *mut Cpu, function: u32, entry_sp: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let sp = unsafe { (*cpu).r[13] };
    machine.record(Event::StackMismatch {
        function,
        entry_sp,
        sp,
    });
    if crate::env::get().check_sp {
        machine.stop(&format!(
            "function 0x{function:08X} returned with sp 0x{sp:08X}, called with 0x{entry_sp:08X}"
        ));
    }
}

pub(super) extern "C" fn host_exception_return(cpu: *mut Cpu, _target: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    let machine = unsafe { machine(cpu) };
    // SAFETY: a callback's CPU is the running one (see the module docs).
    machine.banks.leave(unsafe { &mut *cpu });
}

pub(in crate::nds) extern "C" fn host_undefined(cpu: *mut Cpu, address: u32, raw: u32) {
    // SAFETY: a callback's CPU is the running one (see the module docs).
    unsafe { machine(cpu) }.stop(&format!(
        "undefined instruction 0x{raw:08X} at 0x{address:08X}"
    ));
}

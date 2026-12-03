//! Starting a game: memory as the DS boot process leaves it, the game
//! library loaded, and the first call into its code.

use super::host::{
    host_call, host_exception_return, host_jump, host_read8, host_read16, host_read32,
    host_stack_mismatch, host_tick, host_write8, host_write16, host_write32,
};
use super::*;

/// Where the firmware's user settings are copied at boot.
const USER_SETTINGS_COPY: u32 = 0x027F_FC80;
/// Where the ARM7 leaves the console's MAC address.
const MAC_ADDRESS_COPY: u32 = 0x027F_FCF4;

/// Load the game library and run the game from its ARM9 entry point.
/// Words spread over each overlay's code, sorted by overlay, that are all
/// in RAM only while it is: up to `SIGNATURE_WORDS` non-zero words, each
/// differing from the word other overlays at the same addresses have, so
/// cleared RAM and an overlay loaded over this one do not pass for it.
pub(super) fn overlay_signatures(
    overlays: &HashMap<u16, (u32, Vec<u8>)>,
) -> Vec<(u16, Vec<(u32, u32)>)> {
    const SIGNATURE_WORDS: usize = 8;
    let word = |image: &[u8], offset: usize| {
        image
            .get(offset..offset + 4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
    };
    let mut signatures: Vec<(u16, Vec<(u32, u32)>)> = overlays
        .iter()
        .map(|(&id, (base, image))| {
            let words = image.len() / 4;
            let distinct = |index: usize| {
                let value = word(image, index * 4).unwrap_or(0);
                let address = base + index as u32 * 4;
                value != 0
                    && overlays.iter().all(|(&other, (other_base, other_image))| {
                        other == id
                            || address < *other_base
                            || word(other_image, (address - other_base) as usize) != Some(value)
                    })
            };
            // Evenly spread starting points, each moved on to the next
            // word that tells this overlay apart.
            let mut chosen = Vec::new();
            for slot in 0..SIGNATURE_WORDS {
                let start = slot * words / SIGNATURE_WORDS;
                if let Some(index) = (start..words).find(|&index| distinct(index))
                    && !chosen
                        .iter()
                        .any(|&(address, _)| address == base + index as u32 * 4)
                {
                    chosen.push((base + index as u32 * 4, word(image, index * 4).unwrap_or(0)));
                }
            }
            (id, chosen)
        })
        .filter(|(_, words)| !words.is_empty())
        .collect();
    signatures.sort_unstable_by_key(|&(id, _)| id);
    signatures
}

pub fn boot(cache_root: &Path, rom: &Path, options: Options) -> Result<()> {
    let vars = crate::env::get();
    // Keep test playthroughs independent of the player's save and firmware.
    let state_root = vars
        .state_dir
        .clone()
        .unwrap_or_else(|| cache_root.to_owned());
    fs::create_dir_all(&state_root).map_err(|error| {
        format!(
            "could not create state directory '{}': {error}",
            state_root.display()
        )
    })?;
    let mut backup = Backup::open(state_root.join("save.bin"))?;
    if let Some(root) = &vars.debug_history {
        backup.history = Some(crate::debug::History::open(root.clone(), &backup.data)?);
    }
    let firmware = Firmware::open(state_root.join("firmware.bin"))?;
    if backup.history.is_some() {
        firmware.flush()?;
    }
    let card = Card::open(rom)?;
    let code_dir = cache_root.join("code");
    let manifest_text = fs::read_to_string(code_dir.join("code.json"))
        .map_err(|error| format!("could not read code manifest: {error}"))?;
    let manifest: CodeManifest = serde_json::from_str(&manifest_text)
        .map_err(|error| format!("could not parse code manifest: {error}"))?;
    let arm9 = fs::read(code_dir.join(&manifest.arm9.binary.file))
        .map_err(|error| format!("could not read ARM9 binary: {error}"))?;
    let header = fs::read(code_dir.join("header.bin"))
        .map_err(|error| format!("could not read ROM header (re-run `import`): {error}"))?;
    let program = Program::load(&code_dir)?;
    let startup = (options.auto_continue
        && !vars.soft_restart
        && backup.data.iter().any(|&byte| byte != 0xff))
    .then(|| super::startup::Hooks::find(&program))
    .flatten();

    let create = |path: &Path| {
        fs::File::create(path)
            .map_err(|error| format!("could not create '{}': {error}", path.display()))
    };
    let profile = match &vars.profile {
        Some(path) => {
            let mut file = create(path)?;
            file.write_all(b"frame,game,3d,2d,capture,sound,polygons\n")
                .map_err(|error| format!("could not write '{}': {error}", path.display()))?;
            Some(file)
        }
        None => None,
    };
    let overlay_log = vars.overlay_log.as_deref().map(create).transpose()?;

    let library_path = cache_root
        .join("recomp")
        .join("build")
        .join(crate::recomp::compile::LIBRARY_NAME);
    // SAFETY: the library is the game code built by `build`; it runs no
    // initialisers beyond the C runtime's.
    let library = unsafe { Library::new(&library_path) }.map_err(|error| {
        format!(
            "could not load '{}': {error} (run `build` first)",
            library_path.display()
        )
    })?;
    // SAFETY: both symbols are the library's own exports with these
    // signatures (`gen5host.c` and the generated table), and the table lives as
    // long as the library, which the machine keeps.
    let (set_host, table) = unsafe {
        let set_host = *library
            .get::<unsafe extern "C" fn(*const Host)>(b"gen5_set_host\0")
            .map_err(|error| format!("game library has no gen5_set_host: {error}"))?;
        let table_function = *library
            .get::<unsafe extern "C" fn(*mut u32) -> *const FunctionEntry>(b"gen5_function_table\0")
            .map_err(|error| format!("game library has no gen5_function_table: {error}"))?;
        let mut count = 0;
        let entries = table_function(&mut count);
        (
            set_host,
            std::slice::from_raw_parts(entries, count as usize),
        )
    };

    let mut functions: HashMap<u32, Vec<Target>> = HashMap::new();
    for entry in table {
        functions.entry(entry.address).or_default().push(Target {
            module: entry.module,
            thumb: entry.thumb != 0,
            function: entry.function,
        });
    }
    let overlays = program
        .modules
        .iter()
        .filter_map(|module| match module.id {
            ModuleId::Overlay(id) => Some((id, (module.base, module.bytes.clone()))),
            _ => None,
        })
        .collect::<HashMap<u16, (u32, Vec<u8>)>>();
    let field_menu = FieldMenu::find(
        &arm9,
        manifest.arm9.binary.load_address,
        overlays
            .get(&field_menu::OVERLAY)
            .map(|(base, code)| (*base, code.as_slice())),
    );

    let cpu = Box::into_raw(Box::new(Cpu {
        r: [0; 16],
        n: 0,
        z: 0,
        c: 0,
        v: 0,
        q: 0,
        read_pages: std::ptr::null_mut(),
        write_pages: std::ptr::null_mut(),
        runtime: std::ptr::null_mut(),
        budget: LOOP_BUDGET,
    }));
    let mut machine = Box::new(Machine {
        cpu,
        memory: Memory::new(),
        io: Io::new(),
        banks: Banks::new(MODE_SVC),
        cp15_control: 0x0005_2078,
        cp15_dtcm: 0x0080_000A,
        cp15_itcm: 0x0000_0020,
        functions,
        overlays,
        events: VecDeque::new(),
        control: VecDeque::new(),
        calls: 0,
        poll: (0, 0),
        activity: 0,
        pending_switch: None,
        card,
        fifo_sent: Runs::default(),
        fifo_replies: Runs::default(),
        arm7: arm7::Arm7::new(),
        sound: Sound::default(),
        sound_frame: 0,
        pace: options
            .speed
            .as_ref()
            .map(|speed| Pace::new(speed.clone(), options.real_time)),
        key_repeat: KeyRepeat::find(&arm9, manifest.arm9.binary.load_address),
        backup,
        firmware,
        options,
        presented: 0,
        timing: FrameTiming::default(),
        profile,
        force_gpu: vars.gpu,
        sp_limit: vars.sp_limit,
        loaded: Vec::new(),
        signatures: Vec::new(),
        field_menu,
        field_menu_open: false,
        event_chain: Vec::new(),
        bottom: BottomScreen::default(),
        startup: super::startup::Continue::new(startup),
        overlay_log,
        _library: library,
    });

    // Memory as the firmware leaves it: the ARM9 binary at its load
    // address and the cartridge header copy at 0x027FFE00.
    let load = Memory::main_offset(manifest.arm9.binary.load_address);
    machine.memory.main[load..load + arm9.len()].copy_from_slice(&arm9);
    let header_offset = Memory::main_offset(0x027F_FE00);
    machine.memory.main[header_offset..header_offset + header.len()].copy_from_slice(&header);
    // The ARM7 boot code copies the user settings to shared RAM.
    let settings = Memory::main_offset(USER_SETTINGS_COPY);
    machine.memory.main[settings..settings + firmware::USER_SETTINGS_LENGTH]
        .copy_from_slice(machine.firmware.user_settings());
    // ...and the console's MAC address, which OS_GetMacAddress reads.
    let mac = Memory::main_offset(MAC_ADDRESS_COPY);
    machine.memory.main[mac..mac + 6].copy_from_slice(&machine.firmware.mac());
    // Boot medium: card.
    machine.memory.main[Memory::main_offset(0x027F_FC40)] = 1;
    // The firmware records the boot card's chip ID; the SDK compares later
    // reads against it to detect a pulled-out card.
    for address in [0x027F_F800, 0x027F_FC00] {
        let offset = Memory::main_offset(address);
        machine.memory.main[offset..offset + 4].copy_from_slice(&card::CHIP_ID.to_le_bytes());
    }

    // Both live for the rest of the process from here on, and are reached
    // through these pointers: generated code holds the CPU's, and the CPU
    // holds the machine's in `runtime`.
    let machine = Box::into_raw(machine);
    {
        // SAFETY: both were just made, and nothing else refers to them yet.
        let (cpu, machine_ref) = unsafe { (&mut *cpu, &mut *machine) };
        (cpu.read_pages, cpu.write_pages) = machine_ref.memory.page_tables();
        machine_ref.banks.set_banked_sp(cpu, MODE_IRQ, 0x0080_3FA0);
        machine_ref
            .banks
            .set_banked_sp(cpu, MODE_SYSTEM, 0x0080_3EC0);
        cpu.r[13] = 0x0080_3FC0;
        cpu.runtime = machine.cast::<c_void>();
    }

    let host = Host {
        read8: host_read8,
        read16: host_read16,
        read32: host_read32,
        write8: host_write8,
        write16: host_write16,
        write32: host_write32,
        call: host_call,
        jump: host_jump,
        swi: host_swi,
        mcr: host_mcr,
        mrc: host_mrc,
        read_psr: host_read_psr,
        write_psr: host_write_psr,
        exception_return: host_exception_return,
        undefined: host_undefined,
        hle: crate::nds::threads::host_hle,
        tick: host_tick,
        stack_mismatch: host_stack_mismatch,
    };
    // SAFETY: `gen5_set_host` copies the table, whose callbacks all have the
    // signatures `Gen5Host` declares.
    unsafe { set_host(&host) };

    let entry = manifest.arm9.binary.entry;
    println!(
        "Booting ARM9 entry 0x{entry:08X} with {} functions",
        table.len()
    );
    let seconds = {
        // SAFETY: no guest code has run yet, so nothing else borrows it.
        let machine = unsafe { &*machine };
        if machine.options.speed.is_some() && !machine.key_repeat.is_found() {
            eprintln!(
                "fast-forward: this game's key repeat was not recognised, so menus will repeat keys faster too"
            );
        }
        machine.options.seconds
    };
    // Generated code that loops without calling the runtime cannot be
    // interrupted; after the wall-clock limit, report from another thread.
    // The report reads state the game thread is changing, so it is only a
    // snapshot for diagnosis, and the process exits right after it.
    let watched = machine as usize;
    std::thread::spawn(move || {
        if seconds == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        // SAFETY: the machine is leaked, so the pointer stays valid; the
        // racy read is accepted for a diagnostic snapshot before exiting.
        let machine = unsafe { &mut *(watched as *mut Machine) };
        machine.stop(&format!("wall-clock limit of {seconds}s"));
    });
    let cpu_address = cpu as usize;
    crate::nds::threads::run_boot(move || {
        let cpu = cpu_address as *mut Cpu;
        call_target(cpu, entry);
        // SAFETY: the guest code has returned, so nothing else borrows the
        // machine.
        unsafe { get(cpu) }.stop("the entry function returned");
    })
}

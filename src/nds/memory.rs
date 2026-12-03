//! The ARM9 address space as 4 KiB pages of host memory.
//!
//! Recompiled code reads and writes RAM through the page tables directly;
//! pages left null (I/O, unmapped space) go through the runtime. Mirrors are
//! modelled at page granularity, which is exact for every region except
//! palette and OAM (2 KiB, stored in a 4 KiB page each). VRAM pages follow
//! the bank mapping in `Vram`; unmapped VRAM goes through the runtime.
//!
//! The page tables hold raw pointers into the `Ram` buffers, so those
//! buffers keep their size and place for as long as the memory exists.

use std::ops::{Deref, DerefMut};

use super::vram::Vram;

pub const PAGE_SHIFT: u32 = 12;
const PAGE_COUNT: usize = 1 << (32 - PAGE_SHIFT);

pub const MAIN_RAM_SIZE: usize = 4 * 1024 * 1024;
const ITCM_SIZE: usize = 32 * 1024;
const DTCM_SIZE: usize = 16 * 1024;
const SHARED_WRAM_SIZE: usize = 32 * 1024;
const PAGE: usize = 1 << PAGE_SHIFT;

/// A buffer of guest memory that the page tables point into.
///
/// It can only be read and written as a slice, never resized, and only
/// `nds` can make one, so the pointers into it stay valid. It wraps a `Vec`
/// rather than a `Box<[u8]>` because pointers from `Vec::as_mut_ptr` stay
/// valid while the buffer is also used through slices, where pointers
/// taken through a `Box` would not.
pub struct Ram(Vec<u8>);

impl Ram {
    pub(super) fn zeroed(len: usize) -> Self {
        Self(vec![0; len])
    }

    /// The start of the buffer, for the page tables.
    fn base(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

impl Deref for Ram {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl DerefMut for Ram {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

pub struct Memory {
    pub main: Ram,
    pub itcm: Ram,
    pub dtcm: Ram,
    pub shared_wram: Ram,
    pub palette: Ram,
    pub vram: Vram,
    pub oam: Ram,
    pub bios: Ram,
    /// Host pointers for each guest page, or null where the runtime
    /// handles the access. Filled in place, never resized: the CPU holds
    /// pointers to both tables.
    read_pages: Vec<*mut u8>,
    write_pages: Vec<*mut u8>,
    /// Tightly coupled memory layout, set through CP15.
    pub itcm_enabled: bool,
    pub itcm_end: u32,
    pub dtcm_enabled: bool,
    pub dtcm_base: u32,
    pub dtcm_size: u32,
}

impl Memory {
    pub fn new() -> Self {
        let mut memory = Self {
            main: Ram::zeroed(MAIN_RAM_SIZE),
            itcm: Ram::zeroed(ITCM_SIZE),
            dtcm: Ram::zeroed(DTCM_SIZE),
            shared_wram: Ram::zeroed(SHARED_WRAM_SIZE),
            palette: Ram::zeroed(PAGE),
            vram: Vram::new(),
            oam: Ram::zeroed(PAGE),
            bios: Ram::zeroed(32 * 1024),
            read_pages: vec![std::ptr::null_mut(); PAGE_COUNT],
            write_pages: vec![std::ptr::null_mut(); PAGE_COUNT],
            // The ARM9 BIOS leaves ITCM over the first 32 MiB and DTCM at
            // 0x00800000; the game's startup code moves DTCM.
            itcm_enabled: true,
            itcm_end: 0x0200_0000,
            dtcm_enabled: true,
            dtcm_base: 0x0080_0000,
            dtcm_size: DTCM_SIZE as u32,
        };
        memory.remap();
        memory
    }

    /// The read and write page tables, for the CPU state generated code
    /// reads them from. They stay at these addresses.
    pub(super) fn page_tables(&mut self) -> (*mut *mut u8, *mut *mut u8) {
        (self.read_pages.as_mut_ptr(), self.write_pages.as_mut_ptr())
    }

    /// Rebuild the page tables after a layout change.
    pub fn remap(&mut self) {
        self.read_pages.fill(std::ptr::null_mut());
        self.write_pages.fill(std::ptr::null_mut());
        let map = |pages: &mut [*mut u8], start: u32, end: u32, buffer: &mut Ram| {
            let mask = buffer.len() as u32 - 1;
            let base = buffer.base();
            for page in (start >> PAGE_SHIFT)..(end >> PAGE_SHIFT) {
                let offset = ((page << PAGE_SHIFT) & mask) as usize;
                // SAFETY: buffer lengths are powers of two of at least a
                // page, so `offset` and the page after it are inside it.
                pages[page as usize] = unsafe { base.add(offset) };
            }
        };
        for pages in [&mut self.read_pages, &mut self.write_pages] {
            map(pages, 0x0200_0000, 0x0300_0000, &mut self.main);
            map(pages, 0x0300_0000, 0x0400_0000, &mut self.shared_wram);
            map(pages, 0x0500_0000, 0x0600_0000, &mut self.palette);
            map(pages, 0x0700_0000, 0x0800_0000, &mut self.oam);
            let banks = self.vram.banks.base();
            for page in (0x0600_0000_u32 >> PAGE_SHIFT)..(0x0700_0000 >> PAGE_SHIFT) {
                if let Some(offset) = self.vram.cpu_offset(page << PAGE_SHIFT) {
                    // SAFETY: mapped pieces of VRAM are whole pages inside
                    // the bank buffer.
                    pages[page as usize] = unsafe { banks.add(offset) };
                }
            }
            if self.itcm_enabled {
                map(pages, 0, self.itcm_end, &mut self.itcm);
            }
            if self.dtcm_enabled {
                let end = self
                    .dtcm_base
                    .saturating_add(self.dtcm_size.max(PAGE as u32));
                map(pages, self.dtcm_base, end, &mut self.dtcm);
            }
        }
        map(
            &mut self.read_pages,
            0xFFFF_0000,
            0xFFFF_F000,
            &mut self.bios,
        );
        // `map` cannot reach the last page because `end` would overflow.
        // SAFETY: the BIOS buffer is 32 KiB, so its last page starts at 0x7000.
        self.read_pages[PAGE_COUNT - 1] = unsafe { self.bios.base().add(0x7000) };
    }

    /// Remap only the VRAM pages, after VRAMCNT changed. Games remap banks
    /// several times a frame to upload textures, and rebuilding every page
    /// table each time is slow.
    pub fn remap_vram(&mut self) {
        let tcm_overlaps = |enabled: bool, start: u32, end: u32| {
            enabled && start < 0x0700_0000 && end > 0x0600_0000
        };
        let dtcm_end = self
            .dtcm_base
            .saturating_add(self.dtcm_size.max(PAGE as u32));
        if tcm_overlaps(self.itcm_enabled, 0, self.itcm_end)
            || tcm_overlaps(self.dtcm_enabled, self.dtcm_base, dtcm_end)
        {
            return self.remap();
        }
        let banks = self.vram.banks.base();
        for page in (0x0600_0000_u32 >> PAGE_SHIFT)..(0x0700_0000 >> PAGE_SHIFT) {
            let pointer =
                self.vram
                    .cpu_offset(page << PAGE_SHIFT)
                    .map_or(std::ptr::null_mut(), |offset| {
                        // SAFETY: mapped pieces of VRAM are whole pages
                        // inside the bank buffer.
                        unsafe { banks.add(offset) }
                    });
            self.read_pages[page as usize] = pointer;
            self.write_pages[page as usize] = pointer;
        }
    }

    /// The host byte for a guest address, if the address is mapped.
    pub fn byte(&self, address: u32, write: bool) -> Option<*mut u8> {
        let pages = if write {
            &self.write_pages
        } else {
            &self.read_pages
        };
        let page = pages[(address >> PAGE_SHIFT) as usize];
        // SAFETY: a mapped page has a whole page of its buffer after it.
        (!page.is_null()).then(|| unsafe { page.add((address & (PAGE as u32 - 1)) as usize) })
    }

    pub fn main_offset(address: u32) -> usize {
        (address as usize) & (MAIN_RAM_SIZE - 1)
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_ram_mirrors_and_dtcm_overrides() {
        let mut memory = Memory::new();
        memory.main[0x3F_FE00] = 0xAB;
        // SAFETY: mapped addresses point into live buffers.
        unsafe {
            assert_eq!(*memory.byte(0x027F_FE00, false).unwrap(), 0xAB);
            assert_eq!(*memory.byte(0x023F_FE00, false).unwrap(), 0xAB);
        }
        memory.dtcm_base = 0x027E_0000;
        memory.remap();
        memory.dtcm[0x10] = 0x55;
        // SAFETY: as above.
        unsafe {
            assert_eq!(*memory.byte(0x027E_0010, false).unwrap(), 0x55);
        }
        assert!(memory.byte(0x0400_0000, false).is_none());
        assert!(memory.byte(0xFFFF_0000, true).is_none());
        assert!(memory.byte(0xFFFF_FFFC, false).is_some());
    }

    #[test]
    fn vram_remap_matches_full_remap() {
        let mut memory = Memory::new();
        memory.dtcm_base = 0x027E_0000;
        memory.remap();
        for control in [
            [0x81, 0x89, 0x84, 0x80, 0x82, 0x80, 0x00, 0x81, 0x83],
            [0; 9],
        ] {
            memory.vram.control = control;
            memory.vram.update();
            memory.remap_vram();
            let (read, write) = (memory.read_pages.clone(), memory.write_pages.clone());
            memory.remap();
            assert!(read == memory.read_pages && write == memory.write_pages);
        }
    }
}

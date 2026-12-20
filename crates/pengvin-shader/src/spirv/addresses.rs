use super::Addresses;
use super::lower::LoweringCtx;
use super::ops::*;

impl LoweringCtx<'_> {
    pub(crate) fn title_va(&mut self, address: u32, bytes: u64) -> u32 {
        match self.opts.target.addresses {
            Addresses::Identity => address,
            Addresses::Rebased | Addresses::Segmented => self.rebased(address, bytes),
        }
    }

    pub(crate) fn title_va_bytes(&mut self, address: u32, bytes_u64: u32) -> u32 {
        match self.opts.target.addresses {
            Addresses::Identity => address,
            Addresses::Rebased | Addresses::Segmented => self.rebased_checked_bytes(address, bytes_u64).0,
        }
    }

    pub(crate) fn title_va_checked(&mut self, address: u32, bytes: u64) -> (u32, u32) {
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_u64(0);
        let non_zero = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[address, zero]);
        match self.opts.target.addresses {
            Addresses::Identity => (address, non_zero),
            Addresses::Rebased | Addresses::Segmented => {
                let (rebased, inside) = self.rebased_checked(address, bytes);
                let valid = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[non_zero, inside]);
                (rebased, valid)
            }
        }
    }

    pub(crate) fn memory_va(&mut self, address: u32, bytes: u64) -> u32 {
        if self.harness.is_some() { address } else { self.title_va(address, bytes) }
    }

    fn rebased(&mut self, address: u32, bytes: u64) -> u32 {
        self.rebased_checked(address, bytes).0
    }

    fn rebased_checked(&mut self, address: u32, bytes: u64) -> (u32, u32) {
        let bytes_u64 = self.b.const_u64(bytes.max(1));
        self.rebased_checked_bytes(address, bytes_u64)
    }

    fn rebased_checked_bytes(&mut self, address: u32, bytes: u32) -> (u32, u32) {
        let (offset, inside) = self.arena_offset(address, bytes);
        (self.arena_address(offset), inside)
    }

    pub(super) fn segmented(&self) -> bool {
        self.opts.target.addresses == Addresses::Segmented && self.harness.is_none()
    }

    /// Translate a bounds-checked title offset only after all indexing.
    /// Set 0 contains the actual bases, not a guessed inter-buffer stride.
    pub(super) fn arena_address(&mut self, offset: u32) -> u32 {
        let u64_ty = self.b.ty_u64();
        let (arena, _) = self.b.arena_and_size();
        if !self.segmented() {
            return self.b.emit_res(OP_I_ADD, u64_ty, &[arena, offset]);
        }
        let u32_ty = self.b.ty_u32();
        let globals = self.b.indexed_globals_var();
        let member = self.b.ty_ptr(SC_UNIFORM, u32_ty);
        let flags = self.b.const_u32(2);
        let ptr = self.b.access_chain(member, globals, &[flags]);
        let shift = self.b.load(u32_ty, ptr);
        let index = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[offset, shift]);
        let three = self.b.const_u32(3);
        let slot = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[index, three]);
        let entry = self.b.emit_res(OP_I_ADD, u64_ty, &[arena, slot]);
        let ptr = self.card_ptr(entry, u64_ty, 8 | READ_ONLY_BLOCK);
        let base = self.b.load_aligned(u64_ty, ptr, 8);
        let start = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[index, shift]);
        let local = self.b.emit_res(OP_I_SUB, u64_ty, &[offset, start]);
        self.b.emit_res(OP_I_ADD, u64_ty, &[base, local])
    }

    pub(super) fn arena_offset(&mut self, address: u32, bytes: u32) -> (u32, u32) {
        let u64_ty = self.b.ty_u64();
        let bool_ty = self.b.ty_bool();
        let (_, size) = self.b.arena_and_size();
        let last = self.b.emit_res(OP_I_SUB, u64_ty, &[size, bytes]);
        let mut inside = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[address, last]);
        let zero = self.b.const_u64(0);
        if self.segmented() {
            // A zero-sized format or an underflow must never index past the table.
            let positive = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bytes, zero]);
            let fits = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[bytes, size]);
            let valid = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[positive, fits]);
            inside = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inside, valid]);
        }
        (self.b.select(u64_ty, inside, address, zero), inside)
    }

    pub(crate) fn title_ptr(&mut self, address: u32, ty: u32, bytes: u64, tag: u32) -> u32 {
        let at = self.title_va(address, bytes);
        self.card_ptr(at, ty, tag)
    }

    pub(crate) fn card_ptr(&mut self, at: u32, ty: u32, tag: u32) -> u32 {
        let blk_ty = self.b.ty_phys_buf_block(ty, tag);
        let blk_ptr_ty = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, blk_ty);
        let blk_ptr = self.b.emit_res(OP_CONVERT_U_TO_PTR, blk_ptr_ty, &[at]);
        let elem_ptr_ty = self.b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, ty);
        let zero = self.b.const_u32(0);
        self.b.access_chain(elem_ptr_ty, blk_ptr, &[zero])
    }

    pub(crate) fn title_word(&mut self, address: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        self.title_ptr(address, u32_ty, 4, 4)
    }

    pub(crate) fn card_word(&mut self, at: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        self.card_ptr(at, u32_ty, 4)
    }
}

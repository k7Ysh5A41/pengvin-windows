//! Final driver-side pass for large translated compute modules. Run after
//! literal sampler patching, when offsets in the translation no longer matter.
use super::{dead_code, gvn, mem2reg, ops::*, simplify};

const DONT_UNROLL: u32 = 2;

/// Reduce the work left to the Windows AMD compiler. Only for valid compute
/// modules emitted by our builder. An unrelated generator is left untouched.
/// Returns the number of loops for which unrolling was discouraged.
pub fn compact_compute(words: &mut Vec<u32>) -> usize {
    if !words.starts_with(&[SPIRV_MAGIC, SPIRV_VERSION_1_6, SPIRV_GENERATOR]) || words.len() < 5 {
        return 0;
    }
    // Check framing before calling the translator's internal passes, which
    // assume complete instructions and a known execution model.
    let mut code = &words[5..];
    let mut compute = false;
    while let Some(&first) = code.first() {
        let n = (first >> 16) as usize;
        if n == 0 || n > code.len() {
            return 0;
        }
        if first & 0xffff == OP_ENTRY_POINT {
            if n < 4 || code[1] != EXEC_MODEL_GL_COMPUTE {
                return 0;
            }
            compute = true;
        }
        code = &code[n..];
    }
    if !compute {
        return 0;
    }
    // Not all compute translations enable the builder's SSA pass. Reuse
    // its exact operations rather than relaxing floating-point rules.
    let mut candidate = words.clone();
    mem2reg::promote_function_vars(&mut candidate, None, false);
    simplify::simplify_module(&mut candidate, None);
    gvn::eliminate_redundant_pure(&mut candidate, None);
    dead_code::drop_dead_code(&mut candidate, None);
    if candidate.len() < words.len() {
        *words = candidate;
    }
    // LoopControl is a hint. Never replace explicit loop controls or
    // change the control flow, iteration count or synchronization.
    let mut marked = 0;
    for (at, op, len) in dead_code::instructions(words) {
        if op == OP_LOOP_MERGE && len == 4 && words[at + 3] == LOOP_CONTROL_NONE {
            words[at + 3] = DONT_UNROLL;
            marked += 1;
        }
    }
    marked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spirv::{
        builder::SpirvBuilder,
        tests::{assert_spirv_valid, instructions, words_to_bytes},
    };

    fn loop_module() -> Vec<u32> {
        let mut b = SpirvBuilder::new(EXEC_MODEL_GL_COMPUTE, "main");
        b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &[1, 1, 1]);
        let ty = b.ty_u32();
        let boolean = b.ty_bool();
        let zero = b.const_u32(0);
        let one = b.const_u32(1);
        let bound = b.const_u32(64);
        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let i = b.local_var_init(ty, zero);
        let header = b.alloc_id();
        let body = b.alloc_id();
        let step = b.alloc_id();
        let end = b.alloc_id();
        b.branch(header);
        b.label(header);
        let current = b.load(ty, i);
        let more = b.emit_res(OP_U_LESS_THAN, boolean, &[current, bound]);
        b.loop_merge(end, step);
        b.branch_cond(more, body, end);
        b.label(body);
        let next = b.emit_res(OP_I_ADD, ty, &[current, one]);
        b.store(i, next);
        b.branch(step);
        b.label(step);
        b.branch(header);
        b.label(end);
        let result = b.load(ty, i);
        let ptr_ty = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, ty);
        let addr = b.const_u64(0x2000);
        let ptr = b.emit_res(OP_CONVERT_U_TO_PTR, ptr_ty, &[addr]);
        b.store_aligned(ptr, result, 4);
        b.ret();
        b.finish(entry)
    }

    #[test]
    fn promotes_a_counter_and_keeps_the_loop_and_device_write() {
        let mut module = loop_module();
        let original = module.len();
        assert_spirv_valid(&words_to_bytes(&module));
        assert_eq!(compact_compute(&mut module), 1);
        assert!(module.len() < original);
        assert_spirv_valid(&words_to_bytes(&module));
        let count = |op| {
            instructions(&module)
                .filter(|i| i[0] & 0xffff == op)
                .count()
        };
        assert_eq!(count(OP_PHI), 1);
        assert_eq!(count(OP_STORE), 1);
        assert_eq!(count(OP_LOOP_MERGE), 1);
        let once = module.clone();
        assert_eq!(compact_compute(&mut module), 0);
        assert_eq!(module, once);
    }

    #[test]
    fn validates_a_million_word_compute_module_before_and_after_compaction() {
        let mut module = loop_module();
        // Exercise the same size range as the largest failing compute
        // module without a title file or a GPU. Write the counter back to
        // itself many times through a private function variable.
        let (at, _, _) = dead_code::instructions(&module)
            .into_iter()
            .find(|&(_, op, _)| op == OP_STORE)
            .unwrap();
        let store = [module[at], module[at + 1], module[at + 2]];
        module.splice(at..at, (0..428_300).flat_map(|_| store));
        assert!(module.len() > 1_250_000);
        assert_spirv_valid(&words_to_bytes(&module));
        assert_eq!(compact_compute(&mut module), 1);
        assert!(module.len() < 1024);
        assert_spirv_valid(&words_to_bytes(&module));
    }

    #[test]
    fn incomplete_instructions_do_not_enter_the_passes() {
        for tail in [0, 2 << 16] {
            let mut module = loop_module();
            module.push(tail);
            let before = module.clone();
            assert_eq!(compact_compute(&mut module), 0);
            assert_eq!(module, before);
        }
    }

    #[test]
    fn respects_explicit_loop_controls_and_foreign_modules() {
        let mut module = loop_module();
        let (at, _, _) = dead_code::instructions(&module)
            .into_iter()
            .find(|&(_, op, _)| op == OP_LOOP_MERGE)
            .unwrap();
        module[at + 3] = 1; // Unroll
        assert_eq!(compact_compute(&mut module), 0);
        assert!(instructions(&module).any(|i| i[0] & 0xffff == OP_LOOP_MERGE && i[3] == 1));
        assert_spirv_valid(&words_to_bytes(&module));
        let mut foreign = loop_module();
        foreign[2] = 0x80000;
        let before = foreign.clone();
        assert_eq!(compact_compute(&mut foreign), 0);
        assert_eq!(before, foreign);
    }
}

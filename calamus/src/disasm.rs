//! `CALAMUS_DISASM=1`: print the machine code the JIT makes to stderr, in
//! Intel syntax (with the `disasm` feature, which brings in iced-x86).

use dynasmrt::{AssemblyOffset, ExecutableBuffer};
use iced_x86::{Decoder, DecoderOptions, Formatter, IntelFormatter};

pub(crate) fn dump(buffer: &ExecutableBuffer, entries: &[AssemblyOffset]) {
    if !std::env::var_os("CALAMUS_DISASM").is_some_and(|v| v != "0") {
        return;
    }
    let base = buffer.ptr(AssemblyOffset(0)) as u64;
    let decoder = Decoder::with_ip(64, buffer, base, DecoderOptions::NONE);
    let mut formatter = IntelFormatter::new();
    formatter.options_mut().set_first_operand_char_index(8);
    let mut text = String::new();
    let mut out = String::new();
    for instruction in decoder {
        let offset = (instruction.ip() - base) as usize;
        if entries.iter().any(|e| e.0 == offset) {
            out.push_str("entry:\n");
        }
        text.clear();
        formatter.format(&instruction, &mut text);
        out.push_str(&format!("  {offset:5x}  {text}\n"));
    }
    eprint!("{out}");
}

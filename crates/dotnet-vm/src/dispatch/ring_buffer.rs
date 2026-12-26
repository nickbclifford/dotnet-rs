use dotnetdll::prelude::Instruction;
use gc_arena::static_collect;

#[derive(Default, Clone)]
pub struct InstructionRingBuffer {
    // Store (IP, instruction) and read the opcode name only in `dump`. Method bodies live for
    // the process, so the reference costs nothing to keep. Storing the instruction by value was
    // expensive (each push cloned owning heap data and teardown dropped it, 9% self-time), and
    // storing its name meant calling `Instruction::name()` on every step: a second
    // data-dependent indirect branch per instruction, 8% of the `arithmetic` benchmark.
    buffer: [Option<(usize, &'static Instruction)>; 10],
    index: usize,
}

static_collect!(InstructionRingBuffer);

impl InstructionRingBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn push(&mut self, ip: usize, instruction: &'static Instruction) {
        self.buffer[self.index] = Some((ip, instruction));
        self.index = (self.index + 1) % 10;
    }

    pub fn dump(&self) -> String {
        let mut res = String::new();
        for i in 0..10 {
            let idx = (self.index + i) % 10;
            if let Some((ip, instruction)) = self.buffer[idx] {
                res.push_str(&format!("[{ip:04x}] {}\n", instruction.name()));
            }
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static ADD: Instruction = Instruction::Add;
    static SUBTRACT: Instruction = Instruction::Subtract;
    static LOAD_CONSTANT: Instruction = Instruction::LoadConstantInt32(42);
    static RETURN: Instruction = Instruction::Return;

    #[test]
    fn test_ring_buffer_wrapping() {
        let mut buffer = InstructionRingBuffer::new();
        for i in 0..15 {
            let instruction = if i % 2 == 0 { &ADD } else { &SUBTRACT };
            buffer.push(i, instruction);
        }

        let dump = buffer.dump();
        let lines: Vec<_> = dump.lines().collect();
        assert_eq!(lines.len(), 10);
        for (line, expected_ip) in lines.iter().zip(5..15) {
            assert!(
                line.starts_with(&format!("[{expected_ip:04x}] ")),
                "recent instruction IPs must be ordered: {line}"
            );
            let expected_name = if expected_ip % 2 == 0 {
                "Add"
            } else {
                "Subtract"
            };
            assert!(
                line.ends_with(expected_name),
                "wrong opcode at {expected_ip}: {line}"
            );
        }

        let mut partly_filled = InstructionRingBuffer::new();
        partly_filled.push(31, &LOAD_CONSTANT);
        partly_filled.push(32, &RETURN);
        assert_eq!(
            partly_filled.dump(),
            "[001f] LoadConstantInt32\n[0020] Return\n"
        );
    }
}

use std::fmt::{self, Display, Formatter, Write};
use std::ops::Range;

use pwjs_syntax::ast::{Flow, FunctionKind, ImportPhase, Rules};
use pwjs_syntax::scope::OuterScope;

use crate::op::{Op, Operand};

/// The compiled form of a script or function.
///
/// Registers `0..params` hold the arguments on entry, `undefined` where the
/// caller passed too few. The interpreter must set all other registers to
/// `undefined`, which the compiler relies on for `var`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeBlock {
    pub kind: CodeKind,
    pub flow: Flow,
    /// The `name` of the function. Empty for scripts and anonymous functions.
    pub name: String,
    pub strict: bool,
    /// The parts of sloppy code that are strict: from the first offset up to, but not
    /// including, the second one. Classes are always strict.
    pub strict_parts: Vec<(u32, u32)>,
    /// The source range of the function, which `toString` returns.
    pub source: Range<u32>,
    pub params: u32,
    /// Whether the parameters are just names. Otherwise `arguments` is like in
    /// strict code.
    pub has_simple_params: bool,
    /// The `length` of the function.
    pub length: u32,
    /// Whether the function needs all arguments, not only `params` of them.
    pub uses_arguments: bool,
    /// For a function whose `arguments` object shares its values with the
    /// parameters, the environment slot of each parameter. `None` for one that
    /// is hidden by a later parameter with the same name.
    pub mapped_params: Vec<Option<u32>>,
    pub registers: u32,
    /// How many inline cache slots the code uses.
    pub ics: u32,
    pub code: Vec<u32>,
    pub constants: Vec<Constant>,
    pub functions: Vec<CodeBlock>,
    pub templates: Vec<TemplateStrings>,
    pub evals: Vec<EvalSite>,
    /// What a script declares globally, to set up before it runs.
    pub globals: Vec<Global>,
    /// How a module is connected to others. `None` for anything else.
    pub module: Option<Box<ModuleInfo>>,
    /// Where to continue after an exception. The first one that covers the
    /// instruction counts, so inner ones come before outer ones.
    pub handlers: Vec<Handler>,
    /// Pairs of a code offset and the source offset it comes from, sorted. Only
    /// covers instructions that can throw.
    pub positions: Vec<(u32, u32)>,
}

/// <https://tc39.es/ecma262/#table-additional-fields-of-source-text-module-records>
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleInfo {
    /// Every module that this one mentions, in order and only once.
    pub requests: Vec<ModuleRequest>,
    pub imports: Vec<Import>,
    /// Names with the environment slot of the variable.
    pub local_exports: Vec<(String, u32)>,
    /// Names that another module exports. `None` for all of its exports as an object.
    pub indirect_exports: Vec<(String, u32, Option<String>)>,
    /// The requests of each `export *`.
    pub star_exports: Vec<u32>,
    /// The number of variables.
    pub slots: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRequest {
    pub specifier: String,
    pub attributes: Vec<(String, String)>,
    pub phase: ImportPhase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// An index into the requests.
    pub request: u32,
    /// `None` for all exports as an object, or the source, depending on the phase.
    pub name: Option<String>,
    /// The environment slot of the variable.
    pub slot: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handler {
    /// The instructions it covers: from `start` up to, but not including, `end`.
    pub start: u32,
    pub end: u32,
    /// The instruction to continue with.
    pub target: u32,
    /// The register that receives the exception.
    pub register: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeKind {
    Script,
    Function(FunctionKind),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Number(f64),
    /// The digits, with a prefix such as `0x` unless they are decimal.
    BigInt(Box<str>),
    String(Box<[u16]>),
}

/// What the code for a direct call of `eval` can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalSite {
    pub scopes: Vec<OuterScope>,
    pub rules: Rules,
    pub strict: bool,
}

/// The text of a template with a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateStrings {
    pub parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplatePart {
    /// `None` if it contains an invalid escape.
    pub cooked: Option<Box<[u16]>>,
    pub raw: Box<[u16]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Global {
    pub name: String,
    pub kind: GlobalKind,
    /// Whether `delete` works, which is so for what `eval` declares.
    pub is_deletable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalKind {
    Var,
    Function,
    Let,
    Const,
}

/// A decoded instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    /// The offset of its first word.
    pub offset: u32,
    pub op: Op,
    /// The narrow operands. Unused ones are 0.
    pub narrow: [u16; 3],
    /// The word operands. Unused ones are 0.
    pub words: [u32; 2],
    /// The offset of the next instruction.
    pub end: u32,
}

impl Instruction {
    /// Decodes the instruction at `offset`. Returns `None` if there is none or
    /// the code is malformed.
    pub fn decode(code: &[u32], offset: u32) -> Option<Self> {
        let mut pos = offset as usize;
        let mut next = || {
            let word = *code.get(pos)?;
            pos += 1;
            Some(word)
        };
        let first = next()?;
        let [op, a, b, c] = first.to_le_bytes();
        let mut op = Op::from_byte(op)?;
        let mut narrow = [a, b, c].map(u16::from);
        if op == Op::Wide {
            op = Op::from_byte(a)?;
            let second = next()?;
            narrow = [(first >> 16) as u16, second as u16, (second >> 16) as u16];
        }
        let mut words = [0; 2];
        for word in &mut words[..op.word_operands().len()] {
            *word = next()?;
        }
        Some(Self {
            offset,
            op,
            narrow,
            words,
            end: pos as u32,
        })
    }

    /// Returns the registers that the instruction uses in addition to its operands, or together
    /// with them. The compiler puts these after one of the operands.
    pub fn more_registers(&self) -> [Range<u32>; 3] {
        let [a, b, c] = self.narrow.map(u32::from);
        let count = self.words[0];
        let (first, count) = match self.op {
            Op::Call | Op::New | Op::CopyRest => (c, count),
            Op::CallMethod | Op::SuperCall => (c, count.saturating_add(1)),
            Op::CallSpread | Op::SuperCallSpread => (c, 2),
            Op::NewClass | Op::SetSuper => (a, 2),
            Op::GetSuper => (b, 2),
            Op::Yield | Op::YieldDelegate | Op::AwaitCatch | Op::DelegateResult => (a, 2),
            Op::GetAsyncIterator => (a, 3),
            Op::AsyncIteratorNext
            | Op::AsyncIteratorValue
            | Op::AsyncIteratorClose
            | Op::AsyncIteratorAbandon => (b, 3),
            Op::Concat => (b, count),
            Op::CallEval if count == u32::MAX => (b, 3),
            Op::CallEval => (b, count.saturating_add(2)),
            Op::GetIterator | Op::IteratorClose | Op::IteratorAbandon => (a, 3),
            Op::IteratorNext | Op::IteratorStep | Op::IteratorRest => (b, 3),
            Op::Dispose => (a, 2),
            Op::DisposeNext => (b, 2),
            Op::DisposeResult => return [a..a + 2, b..b + 2, 0..0],
            // This one has pairs in all places.
            Op::DelegateCall => return [a..a + 2, b..b + 3, c..c + 2],
            _ => (0, 0),
        };
        [first..first.saturating_add(count), 0..0, 0..0]
    }

    /// The operands in the order of [`Op`]'s documentation.
    pub fn operands(&self) -> impl Iterator<Item = (Operand, u32)> {
        let narrow = self.op.narrow_operands().iter().copied();
        let words = self.op.word_operands().iter().copied();
        narrow
            .zip(self.narrow.map(u32::from))
            .chain(words.zip(self.words))
    }
}

impl CodeBlock {
    pub fn instructions(&self) -> impl Iterator<Item = Instruction> {
        let decode = |offset| Instruction::decode(&self.code, offset);
        std::iter::successors(decode(0), move |previous| decode(previous.end))
    }

    /// Returns the source offset for the instruction at `offset`, if it can
    /// throw.
    pub fn position(&self, offset: u32) -> Option<u32> {
        let index = self.positions.binary_search_by_key(&offset, |p| p.0).ok()?;
        Some(self.positions[index].1)
    }
}

impl CodeBlock {
    /// Checks that the code, including all nested functions, stays within
    /// bounds. The interpreter relies on this to skip checks of its own:
    ///
    /// - Every instruction decodes, and the last one returns.
    /// - Registers, constants, functions and cache slots exist.
    /// - Jumps and handlers lead to the start of an instruction, and only `Loop`
    ///   goes back.
    ///
    /// Environment slots are not covered, since they depend on other functions.
    pub fn verify(&self) -> Result<(), String> {
        let instructions: Vec<_> = self.instructions().collect();
        let starts: Vec<_> = instructions.iter().map(|i| i.offset).collect();
        let last = instructions.last().ok_or("no instructions")?;
        if last.end as usize != self.code.len() {
            return Err(format!("invalid instruction at {}", last.end));
        }
        if !matches!(last.op, Op::Return | Op::ReturnUndefined) {
            return Err("the last instruction does not return".into());
        }
        if self.params > self.registers {
            return Err("more parameters than registers".into());
        }
        for instruction in &instructions {
            let in_bounds = instruction.operands().all(|(kind, value)| match kind {
                Operand::Dst | Operand::Src => value < self.registers,
                Operand::Const => (value as usize) < self.constants.len(),
                Operand::Function => (value as usize) < self.functions.len(),
                Operand::Template => (value as usize) < self.templates.len(),
                Operand::Eval => (value as usize) < self.evals.len(),
                Operand::Ic => value < self.ics,
                Operand::Target => {
                    let backward = value <= instruction.offset;
                    starts.binary_search(&value).is_ok() && backward == (instruction.op == Op::Loop)
                }
                Operand::Slot | Operand::Hops | Operand::Int | Operand::Count => true,
            });
            let more_in_bounds = instruction
                .more_registers()
                .iter()
                .all(|registers| registers.is_empty() || registers.end <= self.registers);
            if !in_bounds || !more_in_bounds || instruction.op == Op::Wide {
                return Err(format!(
                    "invalid operand at {} in `{}`: {:?}",
                    instruction.offset, self.name, instruction.op
                ));
            }
        }
        for handler in &self.handlers {
            let is_start = |offset| starts.binary_search(&offset).is_ok();
            if handler.register >= self.registers || !is_start(handler.target) {
                return Err(format!("invalid handler in `{}`", self.name));
            }
        }
        self.functions.iter().try_for_each(Self::verify)
    }
}

/// Lists the instructions, then the nested functions in the same way.
impl Display for CodeBlock {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.fmt_at("", f)
    }
}

impl CodeBlock {
    /// `path` is the position of this function in the tree, such as `0.2`.
    fn fmt_at(&self, path: &str, f: &mut Formatter<'_>) -> fmt::Result {
        match self.kind {
            CodeKind::Script => f.write_str("script")?,
            CodeKind::Function(kind) => {
                f.write_str(match self.flow {
                    Flow::Normal => "",
                    Flow::Generator => "generator ",
                    Flow::Async => "async ",
                    Flow::AsyncGenerator => "async generator ",
                })?;
                f.write_str(match kind {
                    FunctionKind::Normal => "function",
                    FunctionKind::Arrow => "arrow",
                    FunctionKind::Method => "method",
                    FunctionKind::Constructor => "constructor",
                    FunctionKind::DerivedConstructor => "derived constructor",
                })?;
                write!(f, " #{path}")?;
                if !self.name.is_empty() {
                    write!(f, " {}", self.name)?;
                }
            }
        }
        let (params, registers, ics) = (self.params, self.registers, self.ics);
        write!(f, " (params {params}, registers {registers}, ics {ics}")?;
        f.write_str(if self.strict { ", strict)\n" } else { ")\n" })?;
        for Global { name, kind, .. } in &self.globals {
            let kind = match kind {
                GlobalKind::Var => "var",
                GlobalKind::Function => "function",
                GlobalKind::Let => "let",
                GlobalKind::Const => "const",
            };
            writeln!(f, "        global {kind} {name}")?;
        }
        for instruction in self.instructions() {
            self.fmt_instruction(&instruction, path, f)?;
        }
        for handler in &self.handlers {
            let Handler {
                start,
                end,
                target,
                register,
            } = handler;
            writeln!(f, "        handler {start}..{end} -> {target}, r{register}")?;
        }
        for (i, function) in self.functions.iter().enumerate() {
            f.write_char('\n')?;
            function.fmt_at(&nested_path(path, i), f)?;
        }
        Ok(())
    }

    fn fmt_instruction(
        &self,
        instruction: &Instruction,
        path: &str,
        f: &mut Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "  {:4}  {:?}", instruction.offset, instruction.op)?;
        for (i, (kind, value)) in instruction.operands().enumerate() {
            f.write_str(if i == 0 { " " } else { ", " })?;
            match kind {
                Operand::Dst | Operand::Src => write!(f, "r{value}")?,
                Operand::Slot => write!(f, "slot {value}")?,
                Operand::Hops => write!(f, "hops {value}")?,
                Operand::Const => match self.constants.get(value as usize) {
                    Some(constant) => constant.fmt(f)?,
                    None => write!(f, "invalid constant {value}")?,
                },
                Operand::Int => write!(f, "{}", value as i32)?,
                Operand::Function => write!(f, "#{}", nested_path(path, value as usize))?,
                Operand::Count => write!(f, "{value}")?,
                Operand::Template => write!(f, "template {value}")?,
                Operand::Eval => write!(f, "eval {value}")?,
                Operand::Target => write!(f, "-> {value}")?,
                Operand::Ic => write!(f, "ic{value}")?,
            }
        }
        f.write_char('\n')
    }
}

fn nested_path(path: &str, index: usize) -> String {
    if path.is_empty() {
        index.to_string()
    } else {
        format!("{path}.{index}")
    }
}

impl Display for Constant {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(value) => write!(f, "{value:?}"),
            Self::BigInt(text) => write!(f, "{text}n"),
            Self::String(value) => write!(f, "{:?}", String::from_utf16_lossy(value)),
        }
    }
}

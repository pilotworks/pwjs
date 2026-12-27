//! Bytecode in the form that the interpreter runs.

use std::cell::{Cell, OnceCell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use pwjs_bytecode::{
    CodeBlock, CodeKind, Constant, EvalSite, Handler, Op, Operand, TemplateStrings,
};
use pwjs_gc::{AnyGc, Gc};
use pwjs_syntax::ast::{Flow, FunctionKind};
use pwjs_syntax::{SourceString, SourceText, is_line_terminator};

use crate::bigints::parse_literal;
use crate::cells::JsBigInt;
use crate::ic::{CallIc, PropertyIc};
use crate::jit::{CompiledCode, Failure, Kind, OptimizedLoop, OptimizedUnit};
use crate::object::Object;
use crate::property::PropertyKey;
use crate::value::Value;
use crate::vm::Vm;

/// The text that code was compiled from.
pub(crate) struct Source {
    name: String,
    /// The script or module that an `import()` in here is relative to.
    referrer: Rc<str>,
    /// The number of the module in its realm, if this is one.
    module: Cell<Option<usize>>,
    text: SourceString,
    /// Where each line starts. Built when a position is needed.
    lines: OnceCell<Vec<usize>>,
}

impl Source {
    pub fn new(name: &str, text: &str) -> Self {
        Self {
            name: name.to_owned(),
            referrer: name.into(),
            module: Cell::new(None),
            text: text.into(),
            lines: OnceCell::new(),
        }
    }

    pub fn set_module(&self, index: usize) {
        self.module.set(Some(index));
    }

    fn text(&self) -> &str {
        SourceText::from(&self.text).text
    }

    /// Creates the source for code in a string, which belongs to `referrer`.
    pub fn from_string(text: SourceString, referrer: Rc<str>) -> Self {
        Self {
            referrer,
            text,
            ..Self::new("<eval>", "")
        }
    }

    /// Returns the 1-based line and column of an offset.
    fn position(&self, offset: usize) -> (usize, usize) {
        let lines = self.lines.get_or_init(|| {
            let mut lines = vec![0];
            for (i, c) in self.text().char_indices() {
                let next = i + c.len_utf8();
                // A CRLF pair ends the line once, at the LF.
                let is_pair = c == '\r' && self.text()[next..].starts_with('\n');
                if is_line_terminator(c) && !is_pair {
                    lines.push(next);
                }
            }
            lines
        });
        let line = lines.partition_point(|start| *start <= offset);
        let column = self.text()[lines[line - 1]..offset].chars().count() + 1;
        (line, column)
    }
}

/// A [`CodeBlock`] whose constants are values. Has passed
/// [`CodeBlock::verify`].
pub(crate) struct Code {
    pub name: String,
    /// `None` for scripts.
    pub kind: Option<FunctionKind>,
    pub flow: Flow,
    pub strict: bool,
    /// The number of the realm that the global variables are in.
    pub realm: u16,
    /// See `CodeBlock::strict_parts`.
    strict_parts: Box<[(u32, u32)]>,
    pub params: u32,
    pub has_simple_params: bool,
    /// The `length` of the function.
    pub length: u32,
    pub uses_arguments: bool,
    /// See `CodeBlock::mapped_params`.
    pub mapped_params: Box<[Option<u32>]>,
    pub registers: u32,
    pub words: Box<[u32]>,
    /// For the instructions with a name. Those have been renumbered.
    pub ics: Box<[PropertyIc]>,
    /// For calls, which have been renumbered too.
    pub call_ics: Box<[CallIc]>,
    pub jit: JitState,
    pub constants: Box<[Value]>,
    /// For each constant that is a string, the property key it stands for.
    pub keys: Box<[Option<PropertyKey>]>,
    /// For each constant that names a global variable, its index in the VM.
    pub globals: Box<[u32]>,
    pub functions: Box<[Gc<Code>]>,
    pub templates: Box<[TemplateSite]>,
    pub evals: Box<[EvalSite]>,
    pub handlers: Box<[Handler]>,
    positions: Box<[(u32, u32)]>,
    source: Rc<Source>,
    /// Where the function is in the source.
    range: Range<u32>,
}

/// How far a function is on its way to machine code.
pub(crate) struct JitState {
    /// Where machine code can start for each position, or 0: in `code`, or in one of the
    /// `units`. Null if there is none.
    pub entries: Cell<*const usize>,
    /// What `entries` points to.
    pub entry_table: OnceCell<Box<[Cell<usize>]>>,
    /// Where machine code can call the function without help, or 0.
    pub direct: Cell<usize>,
    /// Grows with each call and each round of a loop.
    pub heat: Cell<u32>,
    /// Set once the compiler had a look at the function, which can be in vain.
    pub code: OnceCell<Option<CompiledCode>>,
    /// See `Request::loop_counters`. Empty before the function is compiled.
    pub loop_counters: OnceCell<Box<[Cell<u32>]>>,
    /// See `Request::call_counter`.
    pub call_counter: Cell<u32>,
    pub units: RefCell<Vec<Rc<UnitState>>>,
    /// By the position of the `Loop` instruction.
    pub loops: RefCell<Vec<(u32, Rc<LoopState>)>>,
}

impl Default for JitState {
    fn default() -> Self {
        Self {
            entries: Cell::new(std::ptr::null()),
            entry_table: OnceCell::default(),
            call_counter: Cell::default(),
            units: RefCell::default(),
            direct: Cell::new(0),
            heat: Cell::default(),
            code: OnceCell::default(),
            loop_counters: OnceCell::default(),
            loops: RefCell::default(),
        }
    }
}

impl JitState {
    /// Whether optimized code refers to cells.
    pub fn has_cells(&self) -> bool {
        let loops = self.loops.borrow();
        loops.iter().any(|(_, state)| !state.cells.is_empty()) || !self.units.borrow().is_empty()
    }

    /// Makes other code use a unit.
    pub fn install(&self, unit: &OptimizedUnit) {
        for (position, address) in &unit.entries {
            self.set_entry(*position, *address);
        }
    }

    /// Goes back to the baseline code where a unit was in use.
    pub fn uninstall(&self, unit: &OptimizedUnit) {
        let compiled = self.code.get().and_then(Option::as_ref);
        let baseline = &compiled.expect("the function is compiled").entries;
        let table = self.entry_table.get().expect("the function is compiled");
        for (position, address) in &unit.entries {
            if table[*position as usize].get() == *address {
                self.set_entry(*position, baseline[*position as usize]);
            }
        }
    }

    fn set_entry(&self, position: u32, address: usize) {
        let table = self.entry_table.get().expect("the function is compiled");
        table[position as usize].set(address);
        if position == 0 && self.direct.get() != 0 {
            self.direct.set(address);
        }
    }
}

/// What is known about a busy loop.
pub(crate) struct LoopState {
    /// The kinds that the code was compiled for.
    pub kinds: Box<[Kind]>,
    pub code: OptimizedLoop,
    /// The cells that `code` refers to, such as the functions that are a part of it.
    pub cells: Box<[AnyGc]>,
    /// How to get to each function that is a part of `code`.
    pub paths: Box<[CallPath]>,
    /// How often a guess was wrong, and at which instructions.
    pub failures: Cell<u32>,
    pub failed: RefCell<Vec<(CallPath, Failure)>>,
}

/// What is known about a unit, see `jit::OptimizedUnit`.
pub(crate) struct UnitState {
    pub number: u64,
    /// Where it starts.
    pub start: u32,
    /// What the registers held at the start, now and then.
    pub kinds: RefCell<Box<[Kind]>>,
    pub code: OptimizedUnit,
    /// The next ones are as in [`LoopState`].
    pub cells: Box<[AnyGc]>,
    pub paths: Box<[CallPath]>,
    pub failures: Cell<u32>,
    pub failed: RefCell<Vec<(CallPath, Failure)>>,
}

/// The calls that lead from a loop to a function in its machine code: for each, the position
/// and a part of the address of the code, which tells functions apart.
pub(crate) type CallPath = Vec<u32>;

/// A template with a tag.
pub(crate) struct TemplateSite {
    pub strings: TemplateStrings,
    /// The array that the tag gets, once it has been called.
    pub object: Cell<Option<Gc<Object>>>,
}

impl Code {
    /// Whether `new` accepts the function.
    pub fn is_constructor(&self) -> bool {
        self.flow == Flow::Normal && self.kind.is_some_and(FunctionKind::is_constructor)
    }

    /// Whether the instruction at `pc` is strict code.
    #[inline(always)]
    pub fn is_strict_at(&self, pc: u32) -> bool {
        let covers = |(start, end): &(u32, u32)| (*start..*end).contains(&pc);
        self.strict || self.strict_parts.iter().any(covers)
    }

    pub fn is_class_constructor(&self) -> bool {
        matches!(
            self.kind,
            Some(FunctionKind::Constructor | FunctionKind::DerivedConstructor)
        )
    }

    pub fn source_text(&self) -> Vec<u16> {
        let text = SourceText::from(&self.source.text);
        text.units(self.range.start as usize, self.range.end as usize)
    }

    /// Returns the line and column that the instruction at `pc` comes from.
    pub fn position(&self, pc: u32) -> Option<(usize, usize)> {
        let index = self.positions.binary_search_by_key(&pc, |p| p.0).ok()?;
        Some(self.source.position(self.positions[index].1 as usize))
    }

    /// Returns the number of the module that this belongs to.
    pub fn module(&self) -> Option<usize> {
        self.source.module.get()
    }

    pub fn referrer(&self) -> Rc<str> {
        self.source.referrer.clone()
    }

    pub fn source_name(&self) -> &str {
        &self.source.name
    }
}

impl Vm {
    /// Prepares `block` for running. It must have passed [`CodeBlock::verify`].
    pub(crate) fn load(&mut self, block: CodeBlock, source: &Rc<Source>) -> Gc<Code> {
        let kind = match block.kind {
            CodeKind::Script => None,
            CodeKind::Function(kind) => Some(kind),
        };
        let (mut ics, mut call_ics) = (Vec::new(), Vec::new());
        let mut words = block.code.clone();
        let mut keys = vec![None; block.constants.len()];
        let mut globals = vec![u32::MAX; block.constants.len()];
        for instruction in block.instructions() {
            if matches!(
                instruction.op,
                Op::GetNamed | Op::SetNamed | Op::DefineNamed
            ) {
                words[instruction.end as usize - 1] = ics.len() as u32;
                ics.push(PropertyIc::default());
            }
            if matches!(
                instruction.op,
                Op::Call | Op::CallMethod | Op::New | Op::SuperCall
            ) {
                words[instruction.end as usize - 1] = call_ics.len() as u32;
                call_ics.push(CallIc::default());
            }
            if instruction.op.word_operands().first() != Some(&Operand::Const) {
                continue;
            }
            let index = instruction.words[0] as usize;
            if let (Constant::String(name), None) = (&block.constants[index], keys[index]) {
                keys[index] = Some(self.key(name));
            }
            let is_global = matches!(
                instruction.op,
                Op::GetGlobal
                    | Op::GetGlobalForTypeof
                    | Op::SetGlobal
                    | Op::InitGlobal
                    | Op::DeleteGlobal
                    | Op::HasGlobal
                    | Op::CheckGlobal
            );
            if let (true, Some(key)) = (is_global, keys[index]) {
                globals[index] = self.realm.globals.index_of(key);
            }
        }
        let constants = block.constants.into_iter().zip(&keys);
        let constants = constants.map(|(constant, key)| match (constant, key) {
            (Constant::Number(n), _) => Value::from_f64(n),
            (Constant::BigInt(text), _) => {
                Value::from_cell(self.alloc(JsBigInt(parse_literal(&text))))
            }
            (_, Some(PropertyKey::String(string))) => Value::from_cell(*string),
            (Constant::String(units), _) => self.new_string(units),
        });
        let constants = constants.collect();
        let functions = block.functions.into_iter();
        let functions = functions.map(|function| self.load(function, source));
        let functions = functions.collect();
        let templates = block.templates.into_iter().map(|strings| TemplateSite {
            strings,
            object: Cell::new(None),
        });
        self.alloc(Code {
            name: block.name,
            kind,
            flow: block.flow,
            strict: block.strict,
            realm: self.realm.id,
            strict_parts: block.strict_parts.into(),
            params: block.params,
            has_simple_params: block.has_simple_params,
            length: block.length,
            uses_arguments: block.uses_arguments,
            mapped_params: block.mapped_params.into(),
            registers: block.registers,
            words: words.into(),
            ics: ics.into(),
            call_ics: call_ics.into(),
            jit: JitState::default(),
            constants,
            keys: keys.into(),
            globals: globals.into(),
            functions,
            templates: templates.collect(),
            evals: block.evals.into(),
            handlers: block.handlers.into(),
            positions: block.positions.into(),
            source: source.clone(),
            range: block.source,
        })
    }
}

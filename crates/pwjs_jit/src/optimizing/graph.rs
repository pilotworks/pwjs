//! The code of a loop in SSA form.

use pwjs_runtime::jit::{Failure, Intrinsic};

use crate::arm64::Cond;

/// Stands for an operation and for its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(pub u32);

impl Id {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

pub type BlockId = usize;

/// How a result is represented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Repr {
    /// No result. Others can still refer to the operation, to say that they need it.
    None,
    /// A JS value.
    Any,
    /// An int32, with the upper half of the register empty.
    Int,
    Double,
    /// 0 or 1.
    Bool,
    /// Where the slots of an object are.
    Address,
}

/// Structures are given by their addresses, other cells as values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    /// One of the arguments, depending on where the block was entered from.
    Phi,
    /// What a register held before the loop.
    Register(u16),
    /// A word of the header of the frame.
    Header(u8),
    /// The bits of a value.
    Constant(u64),
    Int(i32),
    /// The bits of the number.
    Double(u64),

    // Conversions. The first two know that they get such a number.
    IntOf,
    DoubleOf,
    CheckInt,
    CheckNumber,
    /// The double is an int, and not -0.
    CheckExact,
    IntToDouble,
    /// Like `| 0`.
    Truncate,
    ToAny,

    // Numbers. Those with ints leave the loop if the result is not an int.
    AddInt,
    SubInt,
    MulInt,
    RemInt,
    NegateInt,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    UShrDouble,
    AddDouble,
    SubDouble,
    MulDouble,
    DivDouble,
    RemDouble,
    NegateDouble,
    Math(Intrinsic),

    // Conditions
    CompareInt(Cond),
    CompareDouble(Cond),
    /// Whether a value has these bits.
    Is(u64),
    StrictEquals,
    /// Leaves the loop if comparing could run JS. The result is a boolean as a value.
    LooselyEquals,
    IsTrue,
    Not,

    // Checks. Those with a result return their argument.
    CheckObject,
    CheckStructure(u64),
    /// Prototypes have not changed.
    CheckEpoch(u32),
    /// The value is a function with this code.
    CheckCode(u64),
    CheckIs(u64),
    /// Whether the value is a function with this code.
    HasCode(u64),
    CheckNotEmpty,
    /// The object can get another property that fits into the cell.
    CheckGrows,

    // Objects
    /// The first argument if it is an object, and the second one otherwise.
    ObjectOr,
    NewObject(u64),
    /// Returns the object.
    AddProperty {
        before: u64,
        after: u64,
        slot: u32,
    },
    /// The write barrier for an object or environment.
    MarkDirty,
    /// The address of the slots.
    Slots,
    /// Slots and object. `structure` is what the object has.
    LoadSlot {
        structure: u64,
        slot: u32,
    },
    /// Slots, object and value.
    StoreSlot {
        structure: u64,
        slot: u32,
    },
    /// These work for any object, with the inline cache at this address.
    DefineNamed {
        ic: usize,
        key: usize,
    },
    GetNamed(usize),
    SetNamed(usize),
    /// The prototype of an object, or `null`.
    PrototypeOf,
    /// The object that a function is a method of.
    HomeObject,
    /// The class has no fields and no private methods.
    CheckPlainClass,
    /// Prototype and key.
    GetSuper,
    /// Object and name.
    GetPrivate,
    /// Object, name and value.
    SetPrivate,
    GetElement,
    SetElement,

    // Arrays and other objects with elements
    /// The value is an object with dense elements.
    CheckDense,
    /// The value is an array.
    CheckArray,
    /// The address of the elements, and their number with holes.
    ElementsStart,
    ElementsLength,
    /// The first argument is less than the second one, and not negative.
    CheckIndex,
    /// Start, index and object. Gives `empty` for a hole.
    LoadElement,
    /// Start, index, object and value.
    StoreElement,
    /// The `length` of an array.
    ArrayLength,
    /// Returns the new length.
    PushElement,
    CharCodeAt,
    NewArray(u32),
    DefineElement(u32),
    AppendElement,
    /// Gets the iterable, and gives the iterator.
    GetArrayIterator,
    /// Gets the iterator and its `next`, and gives `empty` at the end.
    StepArray,
    /// Gets the iterator, and whether it is done.
    CloseArrayIterator,

    // Variables
    /// Gets the environment. The number is where the pointer to the code is.
    NewClosure(usize),
    NewEnv(u32),
    CopyEnv,
    /// The environment of a function, or one further out.
    OuterEnv(u16),
    LoadEnv(u16),
    StoreEnv(u16),
    LoadGlobal(u32),
    StoreGlobal(u32),

    AddStrings,
    /// Calls the function of the engine at this index in the program.
    CallNative(usize),
    /// Calls another function, and goes on once that returns. The number is an index into
    /// `Graph::calls`. Gets the callee, the arguments, and what to save.
    Call(usize),
    /// Leaves an instruction to the interpreter, and goes on afterwards.
    Interpret,
    /// The unit goes on here, at this position, after other code ran.
    Resume(u32),
    /// Leaves if the value is `undefined`.
    CheckDefined,
    /// Leaves if the stack has too little room for the functions that are a part of the unit.
    CheckStack,
    /// Leaves the loop if the script has to stop.
    CheckInterrupt,
    /// For testing: leaves the loop when it runs for the last time.
    CountDown,
}

impl Op {
    pub fn repr(self) -> Repr {
        match self {
            Self::CheckEpoch(_)
            | Self::CheckIs(_)
            | Self::MarkDirty
            | Self::StoreSlot { .. }
            | Self::DefineNamed { .. }
            | Self::SetNamed(_)
            | Self::CheckPlainClass
            | Self::SetPrivate
            | Self::SetElement
            | Self::CheckIndex
            | Self::StoreElement
            | Self::DefineElement(_)
            | Self::AppendElement
            | Self::CloseArrayIterator
            | Self::StoreEnv(_)
            | Self::StoreGlobal(_)
            | Self::Call(_)
            | Self::Interpret
            | Self::Resume(_)
            | Self::CheckDefined
            | Self::CheckStack
            | Self::CheckInterrupt
            | Self::CountDown => Repr::None,
            Self::Int(_)
            | Self::IntOf
            | Self::CheckInt
            | Self::CheckExact
            | Self::ElementsLength
            | Self::ArrayLength
            | Self::Truncate
            | Self::AddInt
            | Self::SubInt
            | Self::MulInt
            | Self::RemInt
            | Self::NegateInt
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::Shl
            | Self::Shr
            | Self::UShr => Repr::Int,
            Self::Double(_)
            | Self::DoubleOf
            | Self::CheckNumber
            | Self::IntToDouble
            | Self::UShrDouble
            | Self::AddDouble
            | Self::SubDouble
            | Self::MulDouble
            | Self::DivDouble
            | Self::RemDouble
            | Self::NegateDouble
            | Self::Math(_) => Repr::Double,
            Self::CompareInt(_)
            | Self::CompareDouble(_)
            | Self::Is(_)
            | Self::StrictEquals
            | Self::HasCode(_)
            | Self::IsTrue
            | Self::Not => Repr::Bool,
            Self::Slots | Self::ElementsStart => Repr::Address,
            _ => Repr::Any,
        }
    }

    /// Whether the result is the first argument.
    pub fn returns_argument(self) -> bool {
        matches!(
            self,
            Self::CheckObject
                | Self::CheckStructure(_)
                | Self::CheckCode(_)
                | Self::CheckNotEmpty
                | Self::CheckGrows
                | Self::CheckDense
                | Self::CheckArray
                | Self::AddProperty { .. }
        )
    }

    /// Whether the result is certainly an object.
    pub fn gives_object(self) -> bool {
        matches!(
            self,
            Self::CheckObject
                | Self::CheckStructure(_)
                | Self::CheckCode(_)
                | Self::CheckGrows
                | Self::AddProperty { .. }
                | Self::CheckDense
                | Self::CheckArray
                | Self::NewArray(_)
                | Self::NewClosure(_)
                | Self::GetArrayIterator
                | Self::NewObject(_)
                | Self::ObjectOr
        )
    }

    /// Whether the operation does something that it cannot be left out for.
    pub fn has_effect(self) -> bool {
        matches!(
            self,
            Self::NewObject(_)
                | Self::AddProperty { .. }
                | Self::StoreSlot { .. }
                | Self::DefineNamed { .. }
                | Self::SetNamed(_)
                | Self::SetPrivate
                | Self::SetElement
                | Self::StoreElement
                | Self::PushElement
                | Self::NewArray(_)
                | Self::DefineElement(_)
                | Self::AppendElement
                | Self::GetArrayIterator
                | Self::StepArray
                | Self::CloseArrayIterator
                | Self::NewClosure(_)
                | Self::NewEnv(_)
                | Self::CopyEnv
                | Self::StoreEnv(_)
                | Self::StoreGlobal(_)
                | Self::AddStrings
                | Self::CallNative(_)
                | Self::Call(_)
                | Self::Interpret
                | Self::Resume(_)
                | Self::CheckStack
                | Self::CheckInterrupt
                | Self::CountDown
        )
    }

    /// Whether other code runs here, so that all values are lost afterwards.
    pub fn is_barrier(self) -> bool {
        matches!(self, Self::Call(_) | Self::Interpret | Self::Resume(_))
    }

    /// Whether the value is created wherever something needs it.
    pub fn is_constant(self) -> bool {
        matches!(self, Self::Constant(_) | Self::Int(_))
    }
}

#[derive(Debug, Clone)]
pub struct Inst {
    pub op: Op,
    /// Those after the ones that the operation uses only say what has to come before it.
    pub args: Vec<Id>,
    pub repr: Repr,
    pub block: BlockId,
    /// Where to leave the loop if the operation cannot do its work.
    pub exit: Option<usize>,
}

#[derive(Debug, Clone)]
pub enum End {
    Jump(BlockId),
    Branch {
        condition: Id,
        yes: BlockId,
        no: BlockId,
    },
    Leave(usize),
    /// Goes on with `next`. But if the last instruction left the unit, the interpreter does
    /// that one and comes back at `resume`.
    Resumable {
        next: BlockId,
        resume: BlockId,
    },
    /// Returns from the function of a unit. If the interpreter has to do that, it goes on at
    /// the exit.
    Return {
        value: Id,
        exit: usize,
    },
}

/// A call of a function that is not a part of the unit.
#[derive(Debug, Clone)]
pub struct Call {
    /// The index of the instruction in the program.
    pub node: usize,
    /// The registers for the last arguments of the operation.
    pub saved: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub insts: Vec<Id>,
    /// In the order of the arguments of `Phi`.
    pub preds: Vec<BlockId>,
    pub end: End,
    /// How many loops it is in.
    pub depth: u32,
}

/// What the frame has to look like to go on in the interpreter.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub function: usize,
    pub position: u32,
    /// By register of the first frame. Leaves out what is there already, and what nobody
    /// reads any more.
    pub values: Vec<(u16, Id)>,
}

#[derive(Debug, Clone, Copy)]
pub struct Exit {
    pub snapshot: usize,
    pub failure: Option<(usize, Failure)>,
}

pub struct Loop {
    pub header: BlockId,
    /// The only block before the loop that leads to the header.
    pub before: BlockId,
    /// The blocks that lead back to the header.
    pub ends: Vec<BlockId>,
    /// All of its blocks.
    pub blocks: Vec<bool>,
    /// The state right before the loop.
    pub snapshot: usize,
}

pub struct Graph {
    pub insts: Vec<Inst>,
    pub blocks: Vec<Block>,
    /// All blocks that can be reached, each after those that lead to it, apart from loops.
    pub order: Vec<BlockId>,
    /// Inner loops come first.
    pub loops: Vec<Loop>,
    pub snapshots: Vec<Snapshot>,
    pub exits: Vec<Exit>,
    pub calls: Vec<Call>,
    /// By operation: whether this creates or changes an object that only snapshots use. Such
    /// an object is only created when the loop is left.
    pub is_virtual: Vec<bool>,
}

impl Graph {
    pub fn op(&self, id: Id) -> Op {
        self.insts[id.index()].op
    }

    pub fn repr(&self, id: Id) -> Repr {
        self.insts[id.index()].repr
    }

    /// Follows operations that return their argument to where the value comes from.
    pub fn root(&self, mut id: Id) -> Id {
        while self.op(id).returns_argument() {
            id = self.insts[id.index()].args[0];
        }
        id
    }

    pub fn is_virtual(&self, id: Id) -> bool {
        self.is_virtual.get(id.index()).copied().unwrap_or(false)
    }

    /// Returns the structure of a virtual object, and its properties. `id` is the last
    /// operation that changed it.
    pub fn virtual_object(&self, mut id: Id) -> (u64, Vec<Id>) {
        let mut last = None;
        let mut properties = Vec::new();
        loop {
            let inst = &self.insts[id.index()];
            match inst.op {
                Op::AddProperty { after, .. } => {
                    last = last.or(Some(after));
                    properties.push(inst.args[1]);
                    id = inst.args[0];
                }
                Op::NewObject(structure) => {
                    properties.reverse();
                    return (last.unwrap_or(structure), properties);
                }
                other => unreachable!("{other:?} does not create an object"),
            }
        }
    }

    /// Returns the values that a snapshot needs, with those in virtual objects.
    pub fn snapshot_values(&self, snapshot: usize) -> Vec<Id> {
        let mut values = Vec::new();
        for (_, value) in &self.snapshots[snapshot].values {
            if self.is_virtual(*value) {
                values.extend(self.virtual_object(*value).1);
            } else {
                values.push(*value);
            }
        }
        values
    }

    /// Creates an operation without putting it into its block.
    pub fn create(&mut self, block: BlockId, op: Op, args: Vec<Id>, exit: Option<usize>) -> Id {
        let id = Id(self.insts.len() as u32);
        self.insts.push(Inst {
            op,
            args,
            repr: op.repr(),
            block,
            exit,
        });
        id
    }

    pub fn successors(&self, block: BlockId) -> [Option<BlockId>; 2] {
        match self.blocks[block].end {
            End::Jump(next) => [Some(next), None],
            End::Branch { yes, no, .. } => [Some(yes), Some(no)],
            End::Resumable { next, resume } => [Some(next), Some(resume)],
            End::Leave(_) | End::Return { .. } => [None, None],
        }
    }

    /// Returns the closest dominator of each block, which is the block itself for the first.
    pub fn dominators(&self) -> Vec<BlockId> {
        let mut number = vec![usize::MAX; self.blocks.len()];
        for (at, block) in self.order.iter().enumerate() {
            number[*block] = at;
        }
        let first = self.order[0];
        let mut dominators = vec![usize::MAX; self.blocks.len()];
        dominators[first] = first;
        let mut changed = true;
        while changed {
            changed = false;
            for &block in &self.order[1..] {
                let mut new = usize::MAX;
                for &pred in &self.blocks[block].preds {
                    if dominators[pred] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = pred;
                        continue;
                    }
                    let (mut a, mut b) = (pred, new);
                    while a != b {
                        while number[a] > number[b] {
                            a = dominators[a];
                        }
                        while number[b] > number[a] {
                            b = dominators[b];
                        }
                    }
                    new = a;
                }
                if dominators[block] != new {
                    dominators[block] = new;
                    changed = true;
                }
            }
        }
        dominators
    }
}

/// Whether every way to `block` goes through `other`.
pub fn is_dominated(dominators: &[BlockId], mut block: BlockId, other: BlockId) -> bool {
    while block != other {
        if dominators[block] == block {
            return false;
        }
        block = dominators[block];
    }
    true
}

//! The instruction set.
//!
//! Instructions are sequences of 32-bit words. The first word holds the opcode
//! in its lowest byte, followed by up to three narrow operands of one byte each.
//! Wider operands follow in words of their own.
//!
//! If a narrow operand does not fit in a byte, the instruction takes two words
//! instead of one for this part: `Wide | op << 8 | a << 16`, then `b | c << 16`.

/// What an operand means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    /// A register that the instruction writes.
    Dst,
    /// A register that the instruction reads.
    Src,
    /// A variable in an environment.
    Slot,
    /// How many environments to skip, starting at the callee's own.
    Hops,

    // The rest take a word each.
    /// An index into the constants.
    Const,
    /// A signed integer.
    Int,
    /// An index into the nested functions.
    Function,
    /// An index into the templates.
    Template,
    /// An index into the direct calls of `eval`.
    Eval,
    /// The number of slots or arguments.
    Count,
    /// The word offset of an instruction.
    Target,
    /// An inline cache slot.
    Ic,
}

macro_rules! ops {
    ($($(#[$meta:meta])* $name:ident [$($narrow:ident)*] [$($word:ident)*],)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum Op {
            $($(#[$meta])* $name,)*
        }

        impl Op {
            const ALL: &[Self] = &[$(Self::$name,)*];

            /// The operands packed into the first word, at most three.
            pub fn narrow_operands(self) -> &'static [Operand] {
                match self {
                    $(Self::$name => &[$(Operand::$narrow),*],)*
                }
            }

            /// The operands that take a word each, at most two.
            pub fn word_operands(self) -> &'static [Operand] {
                match self {
                    $(Self::$name => &[$(Operand::$word),*],)*
                }
            }
        }
    };
}

impl Op {
    pub fn from_byte(byte: u8) -> Option<Self> {
        Self::ALL.get(usize::from(byte)).copied()
    }
}

ops! {
    /// Prefix for an instruction with 16-bit narrow operands.
    Wide [] [],

    // Loads
    Move [Dst Src] [],
    LoadConst [Dst] [Const],
    LoadInt [Dst] [Int],
    LoadUndefined [Dst] [],
    LoadNull [Dst] [],
    LoadTrue [Dst] [],
    LoadFalse [Dst] [],
    /// Marks a `let` or `const` in a register as uninitialized.
    LoadEmpty [Dst] [],
    /// Loads the function being called.
    LoadCallee [Dst] [],
    /// Loads `this` for the function being called. In sloppy code that is always
    /// an object.
    LoadThis [Dst] [],
    LoadGlobalThis [Dst] [],
    /// Loads what `new` was called with, or `undefined` for other calls.
    LoadNewTarget [Dst] [],
    /// Loads the object that the callee is a method of, see `SetHomeObject`.
    LoadHomeObject [Dst] [],
    /// Loads the environment that the callee was created in.
    LoadOuterEnv [Dst] [],

    // Closures and environments
    /// Creates a function that closes over the environment in the register.
    NewClosure [Dst Src] [Function],
    /// Creates an environment inside the one in the register. All slots start
    /// out uninitialized.
    NewEnv [Dst Src] [Count],
    /// Creates a copy of an environment, for the next iteration of a `for`.
    CopyEnv [Dst Src] [],
    GetEnv [Dst Src Slot] [],
    /// Environment, slot, value.
    SetEnv [Src Slot Src] [],
    GetOuter [Dst Hops Slot] [],
    /// Hops, slot, value.
    SetOuter [Hops Slot Src] [],

    // Globals: the declarations of all scripts, then the global object
    /// Throws if the variable is missing or uninitialized.
    GetGlobal [Dst] [Const Ic],
    /// Like `GetGlobal`, but a missing variable gives `undefined`.
    GetGlobalForTypeof [Dst] [Const Ic],
    /// In strict code, throws if the variable is missing.
    SetGlobal [Src] [Const Ic],
    /// Initializes a variable that this script declares.
    InitGlobal [Src] [Const],
    DeleteGlobal [Dst] [Const],
    /// Whether the variable exists.
    HasGlobal [Dst] [Const],
    /// Throws that the variable is missing if the register has `false`.
    CheckGlobal [Src] [Const],

    // Objects
    GetNamed [Dst Src] [Const Ic],
    /// Object, value.
    SetNamed [Src Src] [Const Ic],
    /// Destination, object, key.
    GetKeyed [Dst Src Src] [Ic],
    /// Object, key, value.
    SetKeyed [Src Src Src] [Ic],
    /// Destination, object, key.
    DeleteProperty [Dst Src Src] [],
    /// Throws if the value is `undefined` or `null`, which have no properties.
    CheckObject [Src] [],
    /// Converts a key ahead of time, so that using it twice converts it once.
    ToPropertyKey [Dst Src] [],
    // Modules
    /// Hands the environment of a module over, and stops before its first statement. Stores
    /// the coroutine in the first register, where it already is if the module can wait.
    StartModule [Dst Src] [],
    /// Reads the variable of another module that an import refers to. The constant is the
    /// name.
    LoadImport [Dst Src] [Const],
    LoadImportMeta [Dst] [],
    /// The specifier and the options of an `import()`, and its `ImportPhase` as a number.
    ImportCall [Dst Src Src] [Count],

    /// The constants are the pattern and the flags.
    NewRegExp [Dst] [Const Const],
    NewObject [Dst] [],
    /// Object, value. Defines a property of an object literal, which ignores
    /// setters and the prototype.
    DefineNamed [Src Src] [Const Ic],
    /// Object, key, value.
    DefineKeyed [Src Src Src] [],
    /// Object, key, function.
    DefineGetter [Src Src Src] [],
    DefineSetter [Src Src Src] [],
    /// Loads the array of strings that the tag of a template gets, always the same one
    /// for the same place in the source.
    LoadTemplateObject [Dst] [Template],
    /// Creates an array with this many holes.
    NewArray [Dst] [Count],
    /// Array, value. Fills the hole at an index.
    DefineElement [Src Src] [Count],
    /// Appends a value to an array that is still being created.
    ArrayPush [Src Src] [],
    ArrayHole [Src] [],
    /// Array, iterable. Appends everything that the iterable gives.
    ArraySpread [Src Src] [],
    /// Creates an array of the arguments from an index on.
    CreateRest [Dst] [Int],
    /// Object, source. Copies the enumerable properties of the source.
    CopyProperties [Src Src] [],
    /// Destination, source, first key. Creates an object with the enumerable
    /// properties of the source, except for the keys in this many registers.
    CopyRest [Dst Src Src] [Count],
    /// Creates the `arguments` object. If the function maps it to parameters, the
    /// source holds their environment, otherwise it is not used.
    CreateArguments [Dst Src] [],
    /// Object, prototype. Does nothing unless that is an object or `null`.
    SetPrototype [Src Src] [],
    /// Function, key. Names an anonymous function after a key only known now.
    /// The integer is 1 for getters, 2 for setters and otherwise 0.
    NameFunction [Src Src] [Int],

    // Variables that depend on objects, in a `with` or a function with a direct `eval`
    /// Destination, object. If the object has the variable, loads the object and jumps.
    LookupScope [Dst Src] [Const Target],
    /// Loads a variable of an object that `LookupScope` found.
    GetDynamic [Dst Src] [Const],
    /// Object, value.
    SetDynamic [Src Src] [Const],
    /// Creates the object for the variables that `eval` adds to a function.
    NewScopeObject [Dst] [],
    /// Object. Adds a variable, unless it is there already.
    DeclareDynamic [Src] [Const],
    ToObject [Dst Src] [],
    JumpIfEmpty [Src] [Target],

    // Classes
    /// Destination, environment, parent class. Creates a constructor, and its
    /// prototype in the register after the destination. The parent is empty if there
    /// is none. Before, that second register holds the key to name the class after, or
    /// is empty if the code has the name.
    NewClass [Dst Src Src] [Function],
    /// Function, object. Tells a method where `super` starts.
    SetHomeObject [Src Src] [],
    /// Object, key, function. The integer is 1 for getters, 2 for setters and
    /// otherwise 0, here and in the other instructions for methods.
    DefineMethod [Src Src Src] [Int],
    /// Object, key, value.
    DefineField [Src Src Src] [],
    /// Loads a function of the engine by its name.
    LoadHelper [Dst] [Const],
    /// Creates a private name, which works like a symbol that scripts never see.
    NewPrivateName [Dst] [Const],
    /// Object, name, function.
    DefinePrivateMethod [Src Src Src] [Int],
    /// Class, name, function. Defines the method for each new instance.
    AddPrivateMethod [Src Src Src] [Int],
    /// Object, name, value. Throws if the object has the field already.
    DefinePrivateField [Src Src Src] [],
    /// Destination, object, name.
    GetPrivate [Dst Src Src] [],
    /// Object, name, value.
    SetPrivate [Src Src Src] [],
    /// Class, function. The function creates the fields of a new instance.
    SetFieldInitializer [Src Src] [],
    /// Destination, instance, class. Creates the private methods and fields. The
    /// result has no meaning.
    InitializeInstance [Dst Src Src] [],
    /// Throws unless the callee was called by `new`.
    CheckConstructs [] [],
    /// Destination, the running constructor. Loads what `super()` calls.
    GetSuperConstructor [Dst Src] [],
    /// Throws if the source, which holds `this`, is not empty.
    CheckSuperNotCalled [Src] [],
    /// Destination, value to return, `this`. Finds the result of a constructor in a
    /// class with a parent.
    ConstructorResult [Dst Src Src] [],
    /// Destination, home object. Loads the object where `super.name` starts.
    LoadSuperBase [Dst Src] [],
    /// Destination, base, key. `this` is in the register after the base.
    GetSuper [Dst Src Src] [],
    /// Base, key, value. `this` is in the register after the base.
    SetSuper [Src Src Src] [],
    ThrowDeleteSuper [] [],

    // Early uses and constant assignments
    /// Throws a ReferenceError naming the variable if the register is empty.
    CheckInitialized [Src] [Const],
    ThrowUninitialized [] [Const],
    ThrowConstAssign [] [Const],
    /// Throws for the assignment to a call.
    ThrowInvalidTarget [] [],

    // Binary operators
    Add [Dst Src Src] [Ic],
    Sub [Dst Src Src] [Ic],
    Mul [Dst Src Src] [Ic],
    Div [Dst Src Src] [Ic],
    Rem [Dst Src Src] [Ic],
    Exp [Dst Src Src] [Ic],
    Shl [Dst Src Src] [Ic],
    Shr [Dst Src Src] [Ic],
    UShr [Dst Src Src] [Ic],
    BitAnd [Dst Src Src] [Ic],
    BitOr [Dst Src Src] [Ic],
    BitXor [Dst Src Src] [Ic],
    Eq [Dst Src Src] [Ic],
    NotEq [Dst Src Src] [Ic],
    StrictEq [Dst Src Src] [Ic],
    StrictNotEq [Dst Src Src] [Ic],
    Lt [Dst Src Src] [Ic],
    LtEq [Dst Src Src] [Ic],
    Gt [Dst Src Src] [Ic],
    GtEq [Dst Src Src] [Ic],
    In [Dst Src Src] [Ic],
    Instanceof [Dst Src Src] [Ic],

    // Unary operators
    Negate [Dst Src] [Ic],
    BitNot [Dst Src] [Ic],
    /// Converts like `ToNumeric`, then adds one.
    Increment [Dst Src] [Ic],
    Decrement [Dst Src] [Ic],
    /// Unary plus, which rejects BigInts.
    ToNumber [Dst Src] [Ic],
    ToNumeric [Dst Src] [Ic],
    ToString [Dst Src] [],
    /// Destination, first register. Joins the strings in this many registers.
    Concat [Dst Src] [Count],
    Not [Dst Src] [],
    Typeof [Dst Src] [],

    // Control flow
    /// Jumps forward.
    Jump [] [Target],
    JumpIfTrue [Src] [Target],
    JumpIfFalse [Src] [Target],
    /// Jumps if the register is `undefined` or `null`.
    JumpIfNullish [Src] [Target],
    JumpIfNotNullish [Src] [Target],
    JumpIfNotUndefined [Src] [Target],

    // Iterators take three registers: the iterator, its `next` method, and whether
    // it is done. It counts as done while `next` runs, so that nothing closes it if
    // that throws.
    /// Gets the iterator of the source.
    GetIterator [Dst Src] [],
    /// Loads the next value, or jumps if there is none.
    IteratorNext [Dst Src] [Target],
    /// Loads the next value, or `undefined` if there is none.
    IteratorStep [Dst Src] [],
    /// Creates an array of the remaining values.
    IteratorRest [Dst Src] [],
    /// Closes the iterator, unless it is done.
    IteratorClose [Src] [],
    /// Like `IteratorClose`, but ignores exceptions, as there is one already.
    IteratorAbandon [Src] [],

    // Functions that stop and go on later. Their coroutine is an object that keeps the
    // registers in the meantime. Where one goes on, the first destination receives a value
    // and, if there is a second one after it, that tells how: 0 to go on, 1 to return the
    // value, 2 to throw it. Without a second one, the instruction itself throws.
    /// Creates the generator object, which is the coroutine, and returns it to the caller.
    /// The first `next` goes on after this.
    CreateGenerator [Dst] [],
    /// Creates the coroutine of an async function, which has the promise it returns.
    StartAsync [Dst] [],
    /// Destination, value, coroutine. The second destination is a boolean, `true` to
    /// return.
    Yield [Dst Src Src] [],
    /// Destination, result object, coroutine. For `yield*`. The second destination can
    /// also be 2.
    YieldDelegate [Dst Src Src] [],
    /// Destination, value, coroutine.
    Await [Dst Src Src] [],
    // Resources of `using` declarations
    /// Creates the list of what the end of a scope has to dispose of.
    NewResources [Dst] [],
    /// List, value. Adds the value, unless it is `undefined` or `null`. The integer is 1 for
    /// `await using`.
    AddResource [Src Src] [Int],
    /// State, list. Disposes of everything. The state is how the scope ended, as for
    /// `finally`: 1 in the first register if with the exception in the second one. Errors
    /// change that.
    Dispose [Src Src] [],
    /// Value, state, list. Goes on until there is something to wait for, or jumps once
    /// everything is done.
    DisposeNext [Dst Src Src] [Target],
    /// State, result of an `AwaitCatch`. If that is an error, changes the state.
    DisposeResult [Src Src] [],
    /// Like `Await`, with a second destination that is 0 or 2.
    AwaitCatch [Dst Src Src] [],
    /// Destination, coroutine, value. Settles the promise, and loads it.
    AsyncReturn [Dst Src Src] [],
    AsyncThrow [Dst Src Src] [],
    /// Destination, iterator, what `yield*` received. Passes that on to the iterator. The
    /// second destination is 0 for a result, and 1 or 2 if the iterator has no method for
    /// returning or throwing.
    DelegateCall [Dst Src Src] [],
    /// Destination, result of `DelegateCall`. The second destination tells whether that was
    /// the end. The integer is 1 to load the value in any case, otherwise 0 to load the
    /// result itself unless it is the end.
    DelegateResult [Dst Src] [Int],
    ThrowNoThrowMethod [] [],
    /// Like `GetIterator`, for `for await`.
    GetAsyncIterator [Dst Src] [],
    /// Destination, iterator. Calls `next`.
    AsyncIteratorNext [Dst Src] [],
    /// Destination, iterator, awaited result of `next`. Loads the value, or jumps if there
    /// is none.
    AsyncIteratorValue [Dst Src Src] [Target],
    /// Destination, iterator. Calls its `return` method. The result is empty if there is
    /// nothing to wait for.
    AsyncIteratorClose [Dst Src] [],
    /// Like `AsyncIteratorClose`, but ignores exceptions, as there is one already.
    AsyncIteratorAbandon [Dst Src] [],
    /// Throws if the source is not an object.
    CheckIteratorResult [Src] [],

    /// Lists the keys that a `for...in` over the source visits. The result is
    /// not a JS value.
    ForInStart [Dst Src] [],
    /// Loads the next key, or jumps if there is none.
    ForInNext [Dst Src] [Target],
    /// Jumps backward. This is the only way to do so, which makes it the place
    /// to count iterations and to check for interrupts.
    Loop [] [Target],
    /// Destination, callee, first argument. The arguments are in consecutive
    /// registers.
    Call [Dst Src Src] [Count Ic],
    /// Destination, callee, environment. `this` and the arguments follow the callee. If the
    /// callee is the original `eval`, its code can use the variables of this function. A
    /// count of `u32::MAX` means that the arguments are in an array.
    CallEval [Dst Src Src] [Count Eval],
    /// Destination, callee, `this`. The arguments follow `this`.
    CallMethod [Dst Src Src] [Count Ic],
    /// Destination, callee, `this`. The arguments are in an array in the register
    /// after `this`.
    CallSpread [Dst Src Src] [Ic],
    /// Destination, constructor, array of arguments.
    NewSpread [Dst Src Src] [Ic],
    /// Destination, constructor, first argument.
    New [Dst Src Src] [Count Ic],
    /// Destination, constructor, `new.target`. The arguments follow that.
    SuperCall [Dst Src Src] [Count Ic],
    /// Destination, constructor, `new.target`. The arguments are in an array in the
    /// register after that.
    SuperCallSpread [Dst Src Src] [Ic],
    /// Throws a value. Where it goes is in `CodeBlock::handlers`.
    Throw [Src] [],
    Return [Src] [],
    ReturnUndefined [] [],
}

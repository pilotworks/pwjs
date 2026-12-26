//! Code from strings: `eval` and `Function`, and variables that depend on objects.

use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, CompileErrorKind, EvalSite, Op, compile_eval, compile_script};
use pwjs_gc::Gc;
use pwjs_syntax::ast::{Flow, Rules};
use pwjs_syntax::scope::{OuterScope, ScopeKind, analyze_eval, analyze_scopes};
use pwjs_syntax::{
    Arena, ParseError, ParseErrorKind, SourceString, parse_eval, parse_function_expression,
    parse_script,
};

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{Environment, JsString};
use crate::code::Source;
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::jit::Intrinsic;
use crate::object::{Function, NativeFunction, Object, ObjectKind};
use crate::property::{Attributes, PropertyKey};
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// Why some code cannot run.
pub(crate) enum Failure {
    Parse(ParseError),
    Compile(CompileErrorKind),
    /// A syntax error in another file, with the position in it.
    Module(String),
}

impl Failure {
    /// Adds the position in a module to the message.
    pub fn at(self, text: &str, name: &str) -> Self {
        match self {
            Self::Parse(err)
                if !matches!(
                    err.kind,
                    ParseErrorKind::Unsupported(_) | ParseErrorKind::TooDeep
                ) =>
            {
                let (line, column) = err.span.line_column(text);
                Self::Module(format!("{err} ({name}:{line}:{column})"))
            }
            other => other,
        }
    }
}

impl From<ParseError> for Failure {
    fn from(err: ParseError) -> Self {
        Self::Parse(err)
    }
}

impl From<pwjs_bytecode::CompileError> for Failure {
    fn from(err: pwjs_bytecode::CompileError) -> Self {
        Self::Compile(err.kind)
    }
}

impl Vm {
    pub(crate) fn throw_failure(&mut self, failure: Failure) -> Throw {
        let (kind, message) = match failure {
            Failure::Parse(err) => match err.kind {
                ParseErrorKind::Unsupported(feature) => {
                    (ErrorKind::Unsupported, feature.to_owned())
                }
                ParseErrorKind::TooDeep => (ErrorKind::RangeError, err.to_string()),
                _ => (ErrorKind::SyntaxError, err.to_string()),
            },
            Failure::Module(message) => (ErrorKind::SyntaxError, message),
            Failure::Compile(CompileErrorKind::Unsupported(feature)) => {
                (ErrorKind::Unsupported, feature.to_owned())
            }
            Failure::Compile(_) => {
                let message = "the code is too large or nested too deeply";
                (ErrorKind::RangeError, message.to_owned())
            }
        };
        self.throw(kind, message)
    }

    fn load_string(&mut self, code: CodeBlock, text: SourceString) -> Gc<crate::code::Code> {
        debug_assert_eq!(code.verify(), Ok(()));
        // SAFETY: the top frame is on the stack.
        let referrer = self
            .top_frame
            .map(|frame| unsafe { frame.code() }.referrer());
        let source = Rc::new(Source::from_string(text, referrer.unwrap_or("".into())));
        // Constants and nested functions are in vectors until this is done.
        self.without_gc(|vm| vm.load(code, &source))
    }

    /// Compiles code for `eval` to a function without parameters.
    /// <https://tc39.es/ecma262/#sec-performeval>
    pub(crate) fn compile_eval(
        &mut self,
        text: Gc<JsString>,
        site: &EvalSite,
        env: Option<Gc<Environment>>,
    ) -> Result<Gc<Object>> {
        let code = self.parse_eval(text, site)?;
        self.load_eval(code, env)
    }

    fn parse_eval(&mut self, text: Gc<JsString>, site: &EvalSite) -> Result<EvalCode> {
        let text = SourceString::from_units(text.units());
        let arena = Arena::new();
        let compile = || -> std::result::Result<CodeBlock, Failure> {
            let program = parse_eval(&arena, &text, site.rules, site.strict)?;
            let (scopes, scope) = analyze_eval(&program, &site.scopes)?;
            Ok(compile_eval(&program, &scopes, scope)?)
        };
        match compile() {
            Ok(code) => Ok(EvalCode { code, text }),
            Err(failure) => Err(self.throw_failure(failure)),
        }
    }

    fn load_eval(&mut self, eval: EvalCode, env: Option<Gc<Environment>>) -> Result<Gc<Object>> {
        let EvalCode { code, text } = eval;
        self.declare_globals(&code)?;
        let code = self.load_string(code, text);
        let structure = self.root_structure(Some(self.realm.function_prototype));
        let function = ObjectKind::Function(Function::new(code, env));
        Ok(self.alloc(Object::new(structure, function)))
    }

    /// Defines the constructor for generator functions and the like, which is not global.
    pub(crate) fn install_function_class(&mut self, prototype: Gc<Object>, name: &str, flow: Flow) {
        let function = self.new_native(NativeFunction {
            name: name.to_owned(),
            length: 1,
            is_constructor: true,
            intrinsic: Default::default(),
            call: Box::new(move |vm, this, args| create_function(vm, this, args, flow)),
        });
        let key = self.key_from_str("Function");
        let base = self.own_property(self.realm.global_object, key);
        let base = base.expect("`Function` exists").value.downcast();
        self.set_prototype(function, base);
        let value = Value::from_cell(prototype);
        self.define(function, self.names.prototype, value, Attributes::NONE);
        let (key, value) = (self.names.constructor, Value::from_cell(function));
        self.define(prototype, key, value, Attributes::CONFIGURABLE);
    }

    /// Defines the global functions that test262 expects from its host: `evalScript` runs a
    /// script, and `unsupported` fails with an error that scripts cannot catch.
    pub fn define_test_functions(&mut self) {
        let methods: [(&str, u32, Builtin); 4] = [
            ("createRealm", 0, |vm, _, _| {
                let global = vm.create_realm()?;
                vm.in_realm(global.realm.get(), |vm| {
                    vm.define_test_functions();
                    Ok(Value::from_cell(global))
                })
            }),
            ("evalScript", 1, |vm, _, args| {
                let text = SourceString::from_units(vm.to_js_string(arg(args, 0))?.units());
                let arena = Arena::new();
                let compile = || -> std::result::Result<CodeBlock, Failure> {
                    let program = parse_script(&arena, &text)?;
                    let scopes = analyze_scopes(&program)?;
                    Ok(compile_script(&program, &scopes)?)
                };
                let code = compile().map_err(|failure| vm.throw_failure(failure))?;
                vm.declare_globals(&code)?;
                let code = vm.load_string(code, text);
                let structure = vm.null_structure;
                let script = ObjectKind::Function(Function::new(code, None));
                let script = vm.alloc(Object::new(structure, script));
                vm.execute(script, Value::UNDEFINED, &[], Value::UNDEFINED)
            }),
            ("detachArrayBuffer", 1, |vm, _, args| {
                vm.detach_buffer(arg(args, 0))?;
                Ok(Value::NULL)
            }),
            ("unsupported", 0, |vm, _, _| {
                Err(vm.throw(ErrorKind::Unsupported, "this function of the host"))
            }),
        ];
        self.define_methods(self.realm.global_object, &methods);
        let class = Value::from_cell(self.abstract_module_source());
        let key = self.key_from_str("AbstractModuleSource");
        let global = self.realm.global_object;
        self.define(global, key, class, Attributes::HIDDEN);
    }

    /// Defines the global `IsHTMLDDA`, a function that is like `document.all` in browsers.
    /// Machine code does not know about such objects, so there is none from now on. Call this
    /// before running code.
    /// <https://tc39.es/ecma262/#sec-IsHTMLDDA-internal-slot>
    pub fn define_html_dda(&mut self) {
        self.set_jit_compiler(None, 0);
        let function = self.new_native(NativeFunction {
            name: "IsHTMLDDA".to_owned(),
            length: 0,
            is_constructor: false,
            intrinsic: std::cell::Cell::new(Some(Intrinsic::HtmlDda)),
            call: Box::new(|_, _, _| Ok(Value::NULL)),
        });
        let key = self.key_from_str("IsHTMLDDA");
        let global = self.realm.global_object;
        self.define(global, key, Value::from_cell(function), Attributes::HIDDEN);
    }

    /// Whether a scope with this object has the variable `key`.
    /// <https://tc39.es/ecma262/#sec-object-environment-records-hasbinding-n>
    fn has_binding(&mut self, object: Gc<Object>, key: PropertyKey) -> Result<bool> {
        if !self.has_property(object, key)? {
            return Ok(false);
        }
        let hidden = self.get(object, self.symbols.unscopables)?;
        match hidden.downcast::<Object>() {
            Some(hidden) => Ok(!to_boolean(self.get(hidden, key)?)),
            None => Ok(true),
        }
    }

    /// Runs one of the instructions for variables that depend on objects. Returns whether to
    /// jump.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction of its
    /// code.
    #[inline(never)]
    pub(crate) unsafe fn scope_op(
        &mut self,
        op: Op,
        frame: Frame,
        [a, b]: [u32; 2],
        word: u32,
    ) -> Result<bool> {
        // SAFETY: `CodeBlock::verify` checked the registers.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as above.
        let set = |register, value| unsafe { frame.set(register, value) };
        // SAFETY: the frame is on the stack.
        let code = unsafe { frame.code() };
        let object = |value: Value| {
            let object = value.downcast::<Object>();
            object.expect("the register holds an object")
        };
        if op == Op::ToObject {
            let object = self.to_object(get(b))?;
            set(a, Value::from_cell(object));
            return Ok(false);
        }
        if op == Op::NewScopeObject {
            let object = self.new_object(None);
            set(a, Value::from_cell(object));
            return Ok(false);
        }
        // SAFETY: as above. The caller saved the position.
        let strict = code.is_strict_at(unsafe { frame.saved_pc() });
        let key = code.keys[word as usize].expect("the constant is a name");
        match op {
            Op::LookupScope => {
                if self.has_binding(object(get(b)), key)? {
                    set(a, get(b));
                    return Ok(true);
                }
            }
            Op::GetDynamic => {
                let scope = object(get(b));
                let value = if self.has_property(scope, key)? {
                    self.get(scope, key)?
                } else if strict {
                    return Err(self.throw_missing(key));
                } else {
                    Value::UNDEFINED
                };
                set(a, value);
            }
            Op::SetDynamic => {
                let scope = object(get(a));
                if !self.has_property(scope, key)? && strict {
                    return Err(self.throw_missing(key));
                }
                self.set_value(get(a), key, get(b), strict)?;
            }
            Op::DeclareDynamic => {
                let scope = object(get(a));
                if self.own_property(scope, key).is_none() {
                    self.define(scope, key, Value::UNDEFINED, Attributes::DEFAULT);
                }
            }
            _ => unreachable!("{op:?} is not one of these"),
        }
        Ok(false)
    }

    #[cold]
    fn throw_missing(&mut self, key: PropertyKey) -> Throw {
        let message = format!("`{}` is not defined", key.to_string_lossy());
        self.throw(ErrorKind::ReferenceError, message)
    }
}

/// An indirect call, whose code only sees global variables.
/// <https://tc39.es/ecma262/#sec-eval-x>
pub(crate) fn eval(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let Some(text) = arg(args, 0).downcast::<JsString>() else {
        return Ok(arg(args, 0));
    };
    let code = vm.parse_global_eval(text)?;
    vm.run_global_eval(code)
}

/// Code for `eval` that was not loaded yet, so it does not belong to a realm.
pub(crate) struct EvalCode {
    code: CodeBlock,
    text: SourceString,
}

impl Vm {
    /// Compiles code for `eval` that only sees global variables.
    pub(crate) fn parse_global_eval(&mut self, text: Gc<JsString>) -> Result<EvalCode> {
        let site = EvalSite {
            scopes: vec![OuterScope {
                kind: ScopeKind::Script,
                bindings: Vec::new(),
                has_param_expressions: false,
            }],
            rules: Rules::default(),
            strict: false,
        };
        self.parse_eval(text, &site)
    }

    pub(crate) fn run_global_eval(&mut self, code: EvalCode) -> Result {
        let function = self.load_eval(code, None)?;
        self.call(Value::from_cell(function), Value::UNDEFINED, &[])
    }
}

/// <https://tc39.es/ecma262/#sec-createdynamicfunction>
pub(crate) fn function_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    create_function(vm, this, args, Flow::Normal)
}

fn create_function(vm: &mut Vm, this: Value, args: &[Value], flow: Flow) -> Result {
    let (start, proto) = match flow {
        Flow::Normal => ("function", None),
        Flow::Generator => ("function*", Some(Proto::GeneratorFunction)),
        Flow::Async => ("async function", Some(Proto::AsyncFunction)),
        Flow::AsyncGenerator => ("async function*", Some(Proto::AsyncGeneratorFunction)),
    };
    let default = proto.map_or(vm.realm.function_prototype, |proto| vm.proto(proto));
    let new_target = vm.take_new_target(this);
    let mut params = Vec::new();
    let (body, param_args) = args.split_last().unzip();
    for (i, param) in param_args.unwrap_or(&[]).iter().enumerate() {
        if i > 0 {
            params.push(u16::from(b','));
        }
        params.extend_from_slice(vm.to_js_string(*param)?.units());
    }
    let body = match body {
        Some(body) => vm.to_js_string(*body)?.units().to_vec(),
        None => Vec::new(),
    };
    let source = |params: &[u16], body: &[u16], end: &str| {
        let mut units: Vec<u16> = start.encode_utf16().collect();
        units.extend(" anonymous(".encode_utf16());
        units.extend_from_slice(params);
        units.extend("\n) {\n".encode_utf16());
        units.extend_from_slice(body);
        units.extend(end.encode_utf16());
        SourceString::from_units(&units)
    };
    let text = source(&params, &body, "\n}");
    // Each part has to be valid by itself, so that neither can end the other.
    let parts = [source(&params, &[], "}"), source(&[], &body, "\n}")];
    let compile = || -> std::result::Result<CodeBlock, Failure> {
        for part in &parts {
            parse_function_expression(&Arena::new(), part)?;
        }
        let arena = Arena::new();
        let program = parse_function_expression(&arena, &text)?;
        let scopes = analyze_scopes(&program)?;
        Ok(compile_script(&program, &scopes)?)
    };
    let code = compile().map_err(|failure| vm.throw_failure(failure))?;
    let code = vm.load_string(code, text);
    let structure = vm.null_structure;
    let script = ObjectKind::Function(Function::new(code, None));
    let script = vm.alloc(Object::new(structure, script));
    // Runs nothing but the function expression.
    let function = vm.execute(script, Value::UNDEFINED, &[], Value::UNDEFINED)?;
    let object = function
        .downcast::<Object>()
        .expect("the code is a function");
    let name = vm.new_string_from("anonymous");
    object.set_function_name(name);
    let prototype = vm.prototype_for(new_target, default)?;
    vm.set_prototype(object, Some(prototype));
    Ok(function)
}

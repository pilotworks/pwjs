//! What host programs do with values.

use std::cell::RefCell;
use std::rc::Rc;

use pwjs::{Error, ErrorKind, Exception, Runtime, Value};

fn eval_string(runtime: &mut Runtime, source: &str) -> String {
    runtime.eval(source).unwrap().to_string()
}

#[test]
fn objects_and_arrays() {
    let mut runtime = Runtime::new();
    runtime
        .enter(|cx| {
            let object = cx.new_object();
            cx.set(&object, "name", "pwjs")?;
            cx.set(&object, "year", 2026)?;
            let list = cx.new_array(&[1.into(), object.clone().into(), Value::Null, true.into()]);
            cx.set(&object, "list", list.clone())?;
            let global = cx.global();
            cx.set(&global, "config", object.clone())?;
            assert_eq!(cx.get(&list, "length")?, Value::Number(4.0));
            assert_eq!(cx.get(&list, "1")?, Value::Object(object.clone()));
            assert_eq!(cx.to_string(&list.into())?, "1,[object Object],,true");
            Ok(())
        })
        .unwrap();
    let source = "config.name + config.year + (config.list[1] === config)";
    assert_eq!(eval_string(&mut runtime, source), "pwjs2026true");
}

#[test]
fn calls_in_both_directions() {
    let mut runtime = Runtime::new();
    let callbacks = Rc::new(RefCell::new(Vec::new()));
    let sink = callbacks.clone();
    runtime.define_function("later", move |_, args| {
        if let [Value::Function(callback), ..] = args {
            sink.borrow_mut().push(callback.clone());
        }
        Ok(Value::Undefined)
    });
    runtime.define_function("apply", |cx, args| match args {
        [Value::Function(f), rest @ ..] => cx.call(f, "this", rest),
        _ => Err(Exception::type_error("`apply` needs a function")),
    });
    let source =
        "var log = []; later(x => { log.push(x); Promise.resolve().then(() => log.push('job')) });
        apply(function (a, b) { 'use strict'; return this + a + b }, 1, 2)";
    assert_eq!(eval_string(&mut runtime, source), "this12");
    runtime.collect_garbage();
    for callback in callbacks.take() {
        let result = runtime.enter(|cx| cx.call(&callback, (), &[5.into()]));
        assert_eq!(result, Ok(Value::Undefined));
    }
    // Microtasks run before `enter` returns.
    assert_eq!(eval_string(&mut runtime, "log.join()"), "5,job");
}

#[test]
fn exceptions_cross_the_border() {
    let mut runtime = Runtime::new();
    runtime.define_function("fail", |_, args| match args {
        [] => Err("plain".into()),
        [value] => Err(Exception::Value(value.clone())),
        _ => Err(Exception::New(ErrorKind::RangeError, "range".into())),
    });
    let source = "[() => fail(), () => fail(7), () => fail(1, 2)].map(f => {
        try { f() } catch (e) { return e instanceof Error ? e.name + ':' + e.message : e } }).join()";
    assert_eq!(
        eval_string(&mut runtime, source),
        "Error:plain,7,RangeError:range"
    );

    let result = runtime.enter(|cx| {
        let global = cx.global();
        cx.set(&global, "bad", 1)?;
        let object = cx.new_object();
        let Value::Function(freeze) = ({
            let Value::Function(class) = cx.get(&global, "Object")? else {
                panic!()
            };
            cx.get(&class, "freeze")?
        }) else {
            panic!()
        };
        cx.call(&freeze, (), &[object.clone().into()])?;
        // Caught here.
        let caught = cx.set(&object, "x", 1).unwrap_err();
        assert!(matches!(caught, Exception::Value(Value::Object(_))));
        cx.call(&freeze, (), &[])?;
        Err::<(), _>(Exception::type_error("for the caller"))
    });
    let Err(Error { kind, message, .. }) = result else {
        panic!()
    };
    assert_eq!(
        (kind, message.as_str()),
        (ErrorKind::TypeError, "for the caller")
    );
}

#[test]
fn errors_that_scripts_cannot_catch_get_through() {
    let mut runtime = Runtime::new();
    runtime.define_test_functions();
    runtime.define_function("run", |cx, args| match args {
        [Value::Function(f)] => cx.call(f, (), &[]),
        _ => Ok(Value::Undefined),
    });
    let err = runtime
        .eval("try { run(unsupported) } catch {}")
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert_eq!(eval_string(&mut runtime, "1"), "1");
}

#[test]
fn values_stay_alive_and_go_away() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(None);
    let mut kept: Vec<_> = (0..100)
        .map(|i| {
            runtime
                .eval(&format!("({{ i: {i}, data: new Uint8Array(1e5) }})"))
                .unwrap()
        })
        .collect();
    runtime.collect_garbage();
    assert!(runtime.heap_bytes() > 10_000_000);
    let last = kept.pop();
    kept.clear();
    runtime.collect_garbage();
    assert!(runtime.heap_bytes() < 5_000_000, "{}", runtime.heap_bytes());
    let Some(Value::Object(last)) = last else {
        panic!()
    };
    let i = runtime.enter(|cx| cx.get(&last, "i"));
    assert_eq!(i, Ok(Value::Number(99.0)));
}

#[test]
fn constructors_symbols_and_bigints() {
    let mut runtime = Runtime::new();
    let Value::Function(class) = runtime
        .eval("(class { constructor(a) { this.a = a } })")
        .unwrap()
    else {
        panic!()
    };
    let symbol = runtime.eval("var s = Symbol('s'); s").unwrap();
    let result = runtime.enter(|cx| {
        let Value::Object(object) = cx.construct(&class, std::slice::from_ref(&symbol))? else {
            panic!()
        };
        assert_eq!(cx.get(&object, "a")?, symbol);
        assert!(cx.call(&class, (), &[]).is_err());
        let global = cx.global();
        cx.set(
            &global,
            "big",
            Value::BigInt("123456789012345678901234567890".into()),
        )
    });
    assert_eq!(result, Ok(()));
    assert_eq!(
        eval_string(&mut runtime, "big + 1n"),
        "123456789012345678901234567891"
    );
}

#[test]
#[should_panic(expected = "another runtime")]
fn values_belong_to_one_runtime() {
    let object = Runtime::new().eval("({})").unwrap();
    let Value::Object(object) = object else {
        panic!()
    };
    let _ = Runtime::new().enter(|cx| cx.get(&object, "x"));
}

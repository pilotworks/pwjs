//! Scripts, bytes and strings that go between scripts and the host.

use std::cell::RefCell;
use std::rc::Rc;

use pwjs::{Context, ErrorKind, Exception, Key, Object, Runtime, Value};

/// Creates a runtime where scripts can run others, like by inserting a `<script>`.
fn runtime() -> (Runtime, Rc<RefCell<Vec<String>>>) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut runtime = Runtime::new();
    runtime.define_print("print", move |line| sink.borrow_mut().push(line.to_owned()));
    runtime.define_function("insert", |cx, args| {
        let source = cx.to_string(&args[0])?;
        cx.eval_script(&source, "inline.js")
    });
    (runtime, lines)
}

#[test]
fn scripts_run_inside_of_scripts() {
    let (mut runtime, lines) = runtime();
    runtime
        .eval(
            "(function () {
                let hidden = 1;
                Promise.resolve().then(() => print('microtask'));
                const result = insert(`
                    const c = 1; let l = 2; class C {} var v = 3; function f() { return this }
                    Promise.resolve().then(() => print('inner'));
                    print(typeof hidden, this === globalThis, f() === this);
                    v + c`);
                print(result, c, l, typeof C, v, 'c' in globalThis, 'v' in globalThis);
            })();
            print('end');",
        )
        .unwrap();
    let expected = [
        "undefined true true",
        "4 1 2 function 3 false true",
        "end",
        "microtask",
        "inner",
    ];
    assert_eq!(*lines.borrow(), expected);
    lines.take();
    // Later scripts see the variables, and cannot declare them again.
    runtime
        .eval(
            "l++; print(l, c);
            try { insert('let c') } catch (e) { print(e.name) }
            try { insert('c = 5') } catch (e) { print(e.name) }
            try { insert('var x = 1; let a b') } catch (e) { print(e.name, e.message, typeof x) }
            try { insert('\\nfunction g() { throw new Error }\\ng()') }
            catch (e) { print(e.stack.includes('g (inline.js:2'), e.stack.includes('<script>')) }",
        )
        .unwrap();
    let lines = lines.borrow();
    assert_eq!(lines[..3], ["3 1", "SyntaxError", "TypeError"]);
    assert!(lines[3].starts_with("SyntaxError"), "{lines:?}");
    assert!(lines[3].contains("(inline.js:1:18)"), "{lines:?}");
    assert!(lines[3].ends_with("undefined"), "{lines:?}");
    assert_eq!(lines[4], "true true");
}

fn eval_object(cx: &mut Context<'_>, source: &str) -> Object {
    match cx.eval_script(source, "").unwrap() {
        Value::Object(object) => object,
        other => panic!("{other} is no object"),
    }
}

fn kind_of(cx: &mut Context<'_>, error: Exception) -> String {
    match error {
        Exception::Value(Value::Object(error)) => cx.get(&error, "name").unwrap().to_string(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn bytes_go_in() {
    let (mut runtime, lines) = runtime();
    runtime
        .enter(|cx| {
            let global = cx.global();
            let buffer = cx.new_array_buffer(vec![1, 2, 3])?;
            cx.set(&global, "buffer", buffer)?;
            let array = cx.new_uint8_array(&[4u8, 5][..])?;
            cx.set(&global, "array", array)?;
            let empty = cx.new_array_buffer([])?;
            cx.set(&global, "empty", empty)?;
            Ok(())
        })
        .unwrap();
    runtime
        .eval(
            "print(new Uint8Array(buffer), buffer.byteLength, Object.prototype.toString.call(buffer));
            array[0]++;
            print(array, array instanceof Uint8Array, array.buffer.byteLength, empty.byteLength);",
        )
        .unwrap();
    assert_eq!(
        *lines.borrow(),
        ["1,2,3 3 [object ArrayBuffer]", "5,5 true 2 0"]
    );
}

#[test]
fn bytes_come_out() {
    let (mut runtime, _) = runtime();
    let check = |cx: &mut Context<'_>| {
        let source = "var b = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]).buffer; b";
        let buffer = eval_object(cx, source);
        assert_eq!(cx.read_bytes(&buffer)?, [1, 2, 3, 4, 5, 6, 7, 8]);
        let info = cx.bytes_info(&buffer).unwrap();
        assert_eq!(
            (&*info.class, info.offset, info.length),
            ("ArrayBuffer", 0, 8)
        );
        assert_eq!(info.buffer, buffer);

        let array = eval_object(cx, "new Uint16Array(b, 2, 2)");
        let info = cx.bytes_info(&array).unwrap();
        assert_eq!(
            (&*info.class, info.offset, info.length),
            ("Uint16Array", 2, 4)
        );
        assert_eq!(info.buffer, buffer);
        assert_eq!(cx.read_bytes(&array)?, [3, 4, 5, 6]);

        let view = eval_object(cx, "new DataView(b, 5)");
        assert_eq!(cx.bytes_info(&view).unwrap().class, "DataView");
        assert_eq!(cx.read_bytes(&view)?, [6, 7, 8]);

        cx.write_bytes(&array, 1, &[9, 9])?;
        assert_eq!(cx.read_bytes(&buffer)?, [1, 2, 3, 9, 9, 6, 7, 8]);
        // Not beyond the view, although the buffer has room.
        for (offset, count) in [(3, 2), (5, 0), (usize::MAX, 1)] {
            let error = cx.write_bytes(&array, offset, &vec![0; count]).unwrap_err();
            assert_eq!(kind_of(cx, error), "RangeError");
        }
        cx.write_bytes(&array, 4, &[])?;

        eval_object(cx, "b.transfer()");
        for object in [&buffer, &array, &view] {
            let info = cx.bytes_info(object).unwrap();
            assert!(info.is_detached && !info.is_out_of_bounds, "{info:?}");
            assert_eq!(info.length, 0);
            let error = cx.read_bytes(object).unwrap_err();
            assert_eq!(kind_of(cx, error), "TypeError");
            let error = cx.write_bytes(object, 0, &[]).unwrap_err();
            assert_eq!(kind_of(cx, error), "TypeError");
        }
        let empty = eval_object(cx, "new ArrayBuffer(0)");
        assert!(!cx.bytes_info(&empty).unwrap().is_detached);
        assert_eq!(cx.read_bytes(&empty)?, []);

        let source = "var r = new ArrayBuffer(4, { maxByteLength: 8 }); new Uint8Array(r, 2, 2)";
        let array = eval_object(cx, source);
        cx.eval_script("r.resize(3)", "")?;
        let info = cx.bytes_info(&array).unwrap();
        assert!(info.is_out_of_bounds && !info.is_detached, "{info:?}");
        assert!(cx.read_bytes(&array).is_err());

        let shared = eval_object(cx, "new Uint8Array(new SharedArrayBuffer(2))");
        assert!(cx.bytes_info(&shared).unwrap().is_shared);
        cx.write_bytes(&shared, 0, &[1])?;
        assert_eq!(cx.read_bytes(&shared)?, [1, 0]);

        let fixed = eval_object(cx, "new ArrayBuffer(2).transferToImmutable()");
        assert!(cx.bytes_info(&fixed).unwrap().is_immutable);
        let error = cx.write_bytes(&fixed, 0, &[1]).unwrap_err();
        assert_eq!(kind_of(cx, error), "TypeError");

        // Neither what a script claims nor a proxy counts.
        for source in [
            "({ __proto__: Uint8Array.prototype })",
            "new Proxy(new ArrayBuffer(1), {})",
        ] {
            let other = eval_object(cx, source);
            assert_eq!(cx.bytes_info(&other), None);
            let error = cx.read_bytes(&other).unwrap_err();
            assert_eq!(kind_of(cx, error), "TypeError");
        }
        Ok(())
    };
    runtime.enter(check).unwrap();
}

#[test]
fn strings_keep_lone_surrogates() {
    let (mut runtime, lines) = runtime();
    let units = [0x61, 0xd83d, 0x62, 0xdca9];
    let seen = Rc::new(RefCell::new(Value::Undefined));
    let sink = seen.clone();
    runtime.define_function("give", move |_, args| {
        sink.replace(args[0].clone());
        Ok(args[0].clone())
    });
    runtime
        .eval(r"var s = 'a\ud83db\udca9'; print(give(s) === s, give('ab'), give('\u{1f4a9}'))")
        .unwrap();
    assert_eq!(*lines.borrow(), ["true ab \u{1f4a9}"]);
    // This one is valid.
    assert_eq!(*seen.borrow(), Value::from("\u{1f4a9}"));
    runtime
        .enter(|cx| {
            let global = cx.global();
            let value = cx.get(&global, "s")?;
            assert!(matches!(value, Value::Utf16(_)));
            assert_eq!(value, Value::from_utf16(&units));
            assert_eq!(value.to_utf16().unwrap(), units);
            assert_eq!(value.as_text().unwrap(), "a\u{fffd}b\u{fffd}");
            assert_eq!(value.to_string(), "a\u{fffd}b\u{fffd}");
            assert_eq!(cx.to_string(&value)?, "a\u{fffd}b\u{fffd}");
            // Halves that belong together become one character.
            let pair = Value::from_utf16(&[0xd83d, 0xdca9]);
            assert_eq!(pair, Value::from("\u{1f4a9}"));
            assert_eq!(pair.to_utf16().unwrap(), [0xd83d, 0xdca9]);
            assert_eq!(Value::Null.to_utf16(), None);

            let object = eval_object(cx, "({ toString: () => s })");
            assert_eq!(cx.to_js_string(&object.into())?, value);
            assert_eq!(cx.to_js_string(&5.into())?, Value::from("5"));
            let symbol = cx.eval_script("Symbol()", "")?;
            let error = cx.to_js_string(&symbol).unwrap_err();
            assert_eq!(kind_of(cx, error), "TypeError");

            // As the key of a property.
            cx.set(&global, &units[..], 7)?;
            assert_eq!(cx.eval_script("globalThis[s]", "")?, Value::from(7));
            assert_eq!(cx.get(&global, Key::from(units.to_vec()))?, Value::from(7));
            Ok(())
        })
        .unwrap();
    let error = runtime
        .enter(|cx| cx.eval_script("throw s", ""))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Exception);
    assert!(error.message.contains("a\u{fffd}b\u{fffd}"), "{error}");
}

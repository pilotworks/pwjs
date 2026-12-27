//! A program with a class whose objects keep Rust data and callbacks of scripts. Run it with
//! `cargo run -p pwjs --example classes`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pwjs::{
    ClassBuilder, Error, Exception, HostData, Runtime, Tracer, Value, WeakObject, WellKnownSymbol,
};

#[derive(Default)]
struct Counter {
    count: Cell<u32>,
    listeners: RefCell<Vec<WeakObject>>,
}

impl HostData for Counter {
    /// Without this, listeners would go away as soon as only the counter refers to them.
    fn trace(&self, tracer: &mut Tracer<'_, '_>) {
        for listener in self.listeners.borrow().iter() {
            tracer.mark(listener);
        }
    }
}

const SCRIPT: &str = r#"
    class Loud extends Counter {
        increment() { super.increment(); log(`now ${this.count}`); }
    }
    const counter = new Loud();
    counter.listen(() => log(`listener: ${counter.count}`));
    counter.increment();
    counter.increment();
    log([...counter].join());
"#;

fn main() -> Result<(), Error> {
    let mut runtime = Runtime::new();
    runtime.define_function("log", |cx, args| {
        for arg in args {
            println!("[script] {}", cx.to_string(arg)?);
        }
        Ok(Value::Undefined)
    });
    runtime.enter(|cx| {
        let class = ClassBuilder::new("Counter")
            .constructor(0, |cx, new_target, _| {
                cx.construct_instance(new_target, Rc::new(Counter::default()))
            })
            .getter("count", |cx, this| {
                Ok(cx.expect_data::<Counter>(this)?.count.get().into())
            })
            .method("listen", 1, |cx, this, args| {
                let counter = cx.expect_data::<Counter>(this)?;
                let Some(Value::Function(listener)) = args.first() else {
                    return Err(Exception::type_error("a listener is a function"));
                };
                counter.listeners.borrow_mut().push(cx.downgrade(listener));
                Ok(Value::Undefined)
            })
            .method("increment", 0, |cx, this, _| {
                let counter = cx.expect_data::<Counter>(this)?;
                counter.count.set(counter.count.get() + 1);
                // A listener can add others, so the list must not be borrowed.
                let listeners = counter.listeners.borrow().clone();
                for listener in listeners {
                    if let Some(listener) = cx.upgrade(&listener) {
                        cx.call(&listener, this.clone(), &[])?;
                    }
                }
                Ok(Value::Undefined)
            })
            .method(WellKnownSymbol::Iterator, 0, |cx, this, _| {
                let count = cx.expect_data::<Counter>(this)?.count.get();
                let numbers: Vec<_> = (1..=count).map(Value::from).collect();
                let list = cx.new_array(&numbers);
                match cx.get(&list, WellKnownSymbol::Iterator)? {
                    Value::Function(values) => cx.call(&values, list, &[]),
                    _ => Err(Exception::type_error("arrays are not iterable")),
                }
            });
        let class = cx.new_class(class)?;
        let global = cx.global();
        cx.set(&global, "Counter", class)
    })?;
    runtime.eval_named(SCRIPT, "counter.js")?;
    Ok(())
}

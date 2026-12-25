//! A program that lets a script decide about prices. Run it with
//! `cargo run -p pwjs --example embed`.

use pwjs::{Error, Exception, Runtime, Value};

/// In a real program this would come from a file that users can change.
const RULES: &str = r#"
    const discounts = new Map([["books", 0.1], ["games", 0.25]]);

    globalThis.price = ({ kind, amount, unitPrice }) => {
        if (!(amount > 0)) throw new RangeError(`invalid amount: ${amount}`);
        const total = amount * unitPrice * (1 - (discounts.get(kind) ?? 0));
        log(`${kind}: ${total.toFixed(2)}`);
        return total;
    };
"#;

fn main() -> Result<(), Error> {
    let mut runtime = Runtime::new();
    runtime.define_function("log", |cx, args| {
        for arg in args {
            println!("[script] {}", cx.to_string(arg)?);
        }
        Ok(Value::Undefined)
    });
    runtime.eval_named(RULES, "rules.js")?;

    let Value::Function(price) = runtime.eval("price")? else {
        return runtime.enter(|_| Err(Exception::type_error("`price` must be a function")));
    };
    let mut sum = 0.0;
    for (kind, amount, unit_price) in [("books", 3, 12.5), ("games", 1, 60.0), ("toys", 0, 5.0)] {
        let result = runtime.enter(|cx| {
            let order = cx.new_object();
            cx.set(&order, "kind", kind)?;
            cx.set(&order, "amount", amount)?;
            cx.set(&order, "unitPrice", unit_price)?;
            cx.call(&price, (), &[order.into()])
        });
        match result {
            Ok(Value::Number(total)) => sum += total,
            Ok(other) => println!("not a price: {other}"),
            Err(err) => println!("{kind} left out: {err}"),
        }
    }
    println!("total: {sum:.2}");
    Ok(())
}

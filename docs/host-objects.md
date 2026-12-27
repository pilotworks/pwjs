# Host objects

How a program that embeds pwjs gives scripts objects of its own, such as the nodes of a DOM. The engine knows nothing about what they are. It only knows that an object has data of the host, and how to find the JS objects that this data refers to. The code is in `host.rs` and `host_objects.rs`.

## Functions with `this`

`Context::new_method` creates a function that gets `this`. `new_function` stays for those that do not need it. Properties can have symbols as keys: `Key` is a name, a `Symbol`, or a `WellKnownSymbol` such as `Symbol.iterator`.

## Objects with data

Any Rust type that implements `HostData` can be the data of an object. `Context::data` returns it as an `Rc<T>`, or `None` if the object has other data or none. `expect_data` throws a `TypeError` instead, for methods that get the wrong `this`. A `Proxy` around such an object has no data.

It is an `Rc` and not a reference, because a reference would either block the `Context` or outlive the object.

## Classes

`Context::new_class` takes a `ClassBuilder` with methods, accessors, constants and a parent class. The constructor of the class gets a `NewTarget` and returns the object. It usually creates that with `Context::construct_instance`, which takes the prototype from `new.target`, so that JS classes can extend host classes. It can also return an object that exists already. The host creates instances with `Context::new_instance`, which does not call the constructor. A class without a constructor throws a `TypeError` for `new`.

## References to JS objects

| Type | Keeps the object alive |
|---|---|
| `Object` | always, it is a root |
| `WeakObject` | only where `HostData::trace` reports it, and only as long as the object with that data is alive |

Data that keeps an `Object` from which scripts can reach the data again never goes away. So data should contain `WeakObject`s, and report those that it owns:

```rust
impl HostData for Element {
    fn trace(&self, tracer: &mut Tracer<'_, '_>) {
        for listener in self.listeners.borrow().iter() {
            tracer.mark(listener);
        }
    }
}
```

**Mistakes are not unsafe.** A `WeakObject` that nothing keeps alive becomes empty. So a `trace` that forgets one loses an object, but never leads to freed memory. That is why `HostData` is a safe trait, and the API has no `unsafe`.

**There is no write barrier to call.** Every minor collection calls `trace` of all objects with data, as it does with maps and promises. The data can change at any time, also in places outside of the object that `trace` reads. The cost is time in minor collections for programs with very many such objects.

## Objects that live and die together

A tree of the host may have a wrapper for some of its nodes. A script that holds one of them can get to all others, so all have to stay, with the properties that scripts gave them. For that, the host creates one more object for each tree, which scripts never see:

- the data of each wrapper reports the object of the tree;
- the data of the tree object reports all wrappers.

Then the collector finds all of them or none. The tree itself can be anywhere in the host, with a `WeakObject` from each node to its wrapper. A node that moves to another tree gets a reference to another tree object, and is removed from the list of the old one.

## Rules for `trace` and `drop`

- Both run during a collection. They cannot get to a `Context`, and must not wait for anything.
- `trace` must not need a `RefCell` that is borrowed mutably while JS objects are created. If it panics, the collection completes, and then the panic goes on.
- `drop` of the data runs once the object is gone and nobody else has the `Rc`. The order among several objects is not defined.

See `crates/pwjs/examples/classes.rs` for a complete program.

//! Classes and objects of the host, see `docs/host-objects.md`.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc, Weak};

use pwjs::{
    ClassBuilder, Context, ErrorKind, Exception, HostData, Object, PropertyFlags, Runtime, Tracer,
    Value, WeakObject, WellKnownSymbol,
};

fn eval_string(runtime: &mut Runtime, source: &str) -> String {
    runtime.eval(source).unwrap().to_string()
}

/// Makes a class a global variable.
fn define_class(cx: &mut Context<'_>, class: ClassBuilder) -> Result<Object, Exception> {
    let class = cx.new_class(class)?;
    let global = cx.global();
    cx.set(&global, class.name(), class.clone())?;
    Ok(class)
}

struct Point {
    x: Cell<f64>,
    y: f64,
}

impl HostData for Point {}

struct Other;

impl HostData for Other {}

fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => *n,
        _ => 0.0,
    }
}

fn point_class() -> ClassBuilder {
    ClassBuilder::new("Point")
        .constructor(2, |cx, new_target, args| {
            let point = Point {
                x: number(args.first()).into(),
                y: number(args.get(1)),
            };
            cx.construct_instance(new_target, Rc::new(point))
        })
        .accessor(
            "x",
            |cx, this| Ok(cx.expect_data::<Point>(this)?.x.get().into()),
            |cx, this, value| {
                cx.expect_data::<Point>(this)?.x.set(number(Some(value)));
                Ok(())
            },
        )
        .getter("y", |cx, this| Ok(cx.expect_data::<Point>(this)?.y.into()))
        .method("plus", 1, |cx, this, args| {
            let (a, b) = (
                cx.expect_data::<Point>(this)?,
                cx.expect_data::<Point>(args.first().unwrap_or(&Value::Undefined))?,
            );
            let global = cx.global();
            let Value::Function(class) = cx.get(&global, "Point")? else {
                return Err("`Point` is gone".into());
            };
            let sum = Point {
                x: (a.x.get() + b.x.get()).into(),
                y: a.y + b.y,
            };
            Ok(cx.new_instance(&class, Rc::new(sum))?.into())
        })
        .method(WellKnownSymbol::Iterator, 0, |cx, this, _| {
            let point = cx.expect_data::<Point>(this)?;
            let list = cx.new_array(&[point.x.get().into(), point.y.into()]);
            let Value::Function(values) = cx.get(&list, WellKnownSymbol::Iterator)? else {
                return Err("arrays are iterable".into());
            };
            cx.call(&values, list, &[])
        })
        .static_method("origin", 0, |cx, this, _| match this {
            Value::Function(class) => cx.construct(class, &[]),
            _ => Err(Exception::type_error("`this` is not a class")),
        })
        .constant("DIMENSIONS", 2)
}

fn runtime_with_points() -> Runtime {
    let mut runtime = Runtime::new();
    runtime
        .enter(|cx| define_class(cx, point_class()).map(drop))
        .unwrap();
    runtime
}

#[test]
fn functions_get_this() {
    let mut runtime = Runtime::new();
    runtime
        .enter(|cx| {
            let method = cx.new_method("describe", 1, |_, this, args| {
                Ok(format!("{this} {}", args.len()).into())
            });
            let global = cx.global();
            cx.set(&global, "describe", method)
        })
        .unwrap();
    let source = "[describe.call(5), describe.call(null, 1), describe.call(describe),
        ({ describe }).describe(), describe(), describe.length, describe.name].join()";
    let expected = "5 0,null 1,[function describe] 0,[object] 0,undefined 0,1,describe";
    assert_eq!(eval_string(&mut runtime, source), expected);
}

#[test]
fn instances_have_members() {
    let mut runtime = runtime_with_points();
    let source = "
        const p = new Point(1, 2), q = p.plus(new Point(10, 20));
        q.x += 0.5;
        [...q, Point.origin().x, p.DIMENSIONS, Point.DIMENSIONS, p instanceof Point,
            q.constructor === Point, Object.keys(p), Object.keys(Point.prototype),
            Point.length, Point.name, Point.prototype.plus.length,
            Object.getOwnPropertyDescriptor(Point.prototype, 'x').set.name,
            Point.prototype[Symbol.iterator].name].join('|')";
    let expected = "11.5|22|0|2|2|true|true|||2|Point|1|set x|[Symbol.iterator]";
    assert_eq!(eval_string(&mut runtime, source), expected);
}

#[test]
fn wrong_uses_throw() {
    let mut runtime = runtime_with_points();
    runtime
        .enter(|cx| {
            let other = cx.new_data_object(Rc::new(Other));
            let global = cx.global();
            cx.set(&global, "other", other)?;
            define_class(cx, ClassBuilder::new("Hidden")).map(drop)
        })
        .unwrap();
    let source = "
        function kind(f) { try { return f() } catch (e) { return e.constructor.name } }
        const get = Object.getOwnPropertyDescriptor(Point.prototype, 'y').get;
        [() => Point(1, 2), () => get.call({}), () => get.call(other), () => get.call(1),
            () => get.call(new Proxy(new Point, {})), () => Point.prototype.y,
            () => get.call(Object.create(new Point)), () => new Hidden,
            () => { class A extends Hidden {} new A }, () => new Point().plus.call(),
            () => { 'use strict'; new Point().y = 1 },
            () => { 'use strict'; Point.DIMENSIONS = 1 },
            () => { 'use strict'; Point.prototype = 1 },
        ].map(kind).join()";
    assert_eq!(
        eval_string(&mut runtime, source),
        ["TypeError"; 13].join(",")
    );
}

#[test]
fn js_classes_extend_host_classes() {
    let mut runtime = runtime_with_points();
    let source = "
        class Named extends Point {
            #name; extra = this.x;
            constructor(name, ...rest) { super(...rest); this.#name = name }
            get name() { return this.#name }
            get y() { return super.y * 2 }
        }
        const n = new Named('n', 3, 4);
        function F() {}
        const odd = Reflect.construct(Point, [7], F);
        function G() {}
        G.prototype = 5;
        const fallback = Reflect.construct(Point, [8], G);
        [n.name, n.x, n.y, n.extra, n instanceof Point, Named.origin().constructor === Named,
            new (class extends Named {})('m', 6).x, odd instanceof Point, odd instanceof F,
            Object.getOwnPropertyDescriptor(Point.prototype, 'x').get.call(odd),
            fallback.x].join()";
    let expected = "n,3,8,3,true,true,6,false,true,7,8";
    assert_eq!(eval_string(&mut runtime, source), expected);
}

#[test]
fn host_classes_extend_others() {
    let mut runtime = runtime_with_points();
    runtime
        .enter(|cx| {
            let mut parent = cx.global();
            for name in ["Point", "A", "B", "C"] {
                let global = cx.global();
                if name != "Point" {
                    let class = ClassBuilder::new(name)
                        .extends(&parent)
                        .enumerable()
                        .method(format!("is{name}"), 0, |_, _, _| Ok(true.into()));
                    define_class(cx, class)?;
                }
                let Value::Function(class) = cx.get(&global, name)? else {
                    return Err("it is a class".into());
                };
                parent = class;
            }
            let point = Point {
                x: 1.0.into(),
                y: 9.0,
            };
            let object = cx.new_instance(&parent, Rc::new(point))?;
            let tag = PropertyFlags {
                configurable: true,
                ..PropertyFlags::default()
            };
            let Value::Object(prototype) = cx.get(&parent, "prototype")? else {
                return Err("a class has a prototype".into());
            };
            cx.define(&prototype, WellKnownSymbol::ToStringTag, "C", tag)?;
            let global = cx.global();
            cx.set(&global, "c", object)
        })
        .unwrap();
    let source = "const names = []; for (const name in c) names.push(name);
        [c.y, c.isA(), c.isC(), c instanceof A, c instanceof Point, String(c), names,
            Object.getPrototypeOf(C) === B, C.origin === Point.origin].join()";
    let expected = "9,true,true,true,true,[object C],isC,isB,isA,true,true";
    assert_eq!(eval_string(&mut runtime, source), expected);

    let error = runtime.enter(|cx| {
        let object = cx.new_object();
        cx.new_class(ClassBuilder::new("X").extends(&object))
    });
    assert_eq!(error.unwrap_err().kind, ErrorKind::TypeError);
}

#[test]
fn constructors_can_return_existing_objects() {
    let mut runtime = Runtime::new();
    runtime
        .enter(|cx| {
            let only = cx.new_data_object(Rc::new(Other));
            let only = RefCell::new(Some(only));
            let class = ClassBuilder::new("Single").constructor(0, move |_, new_target, _| {
                assert_eq!(
                    new_target.target() == new_target.class(),
                    only.borrow().is_some()
                );
                only.take().ok_or_else(|| "only one".into())
            });
            define_class(cx, class).map(drop)
        })
        .unwrap();
    let source = "const o = new Single; let e; try { new (class extends Single {}) }
        catch (error) { e = error.message } typeof o + e";
    assert_eq!(eval_string(&mut runtime, source), "objectonly one");
}

/// A node of a tree that lives outside of the engine.
struct Node {
    parent: RefCell<Weak<Node>>,
    children: RefCell<Vec<Rc<Node>>>,
    wrapper: RefCell<Option<WeakObject>>,
}

impl Node {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            parent: RefCell::default(),
            children: RefCell::default(),
            wrapper: RefCell::default(),
        })
    }
}

/// What the wrappers of a tree have in common. No script can see its object.
struct Tree {
    wrappers: RefCell<Vec<WeakObject>>,
}

impl HostData for Tree {
    fn trace(&self, tracer: &mut Tracer<'_, '_>) {
        for wrapper in self.wrappers.borrow().iter() {
            tracer.mark(wrapper);
        }
    }
}

struct Wrapper {
    node: Rc<Node>,
    tree: RefCell<WeakObject>,
    listeners: RefCell<Vec<WeakObject>>,
    drops: Rc<Cell<u32>>,
}

impl HostData for Wrapper {
    fn trace(&self, tracer: &mut Tracer<'_, '_>) {
        tracer.mark(&self.tree.borrow());
        for listener in self.listeners.borrow().iter() {
            tracer.mark(listener);
        }
    }
}

impl Drop for Wrapper {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

/// Defines `Node` with `append`, `remove`, `parent`, `child`, `listen` and `fire`.
fn runtime_with_nodes() -> (Runtime, Rc<Cell<u32>>) {
    let mut runtime = Runtime::new();
    let drops = Rc::new(Cell::new(0));

    fn wrapper_of(cx: &mut Context<'_>, node: Option<Rc<Node>>) -> Value {
        // Every node has a wrapper here, as only scripts create them.
        let wrapper = node.and_then(|node| node.wrapper.borrow().clone());
        match wrapper {
            Some(wrapper) => cx.upgrade(&wrapper).expect("the tree keeps it").into(),
            None => Value::Null,
        }
    }

    fn move_to(cx: &mut Context<'_>, node: &Rc<Node>, tree: &WeakObject) {
        let weak = node.wrapper.borrow().clone().expect("it has one");
        let object = cx.upgrade(&weak).expect("the tree keeps it");
        let wrapper: Rc<Wrapper> = cx.data(&object).expect("it is a wrapper");
        let old = cx.upgrade(&wrapper.tree.borrow()).expect("it is alive");
        let old: Rc<Tree> = cx.data(&old).expect("it is a tree");
        old.wrappers
            .borrow_mut()
            .retain(|other| !other.is_same(&weak));
        let new = cx.upgrade(tree).expect("it is alive");
        let new: Rc<Tree> = cx.data(&new).expect("it is a tree");
        new.wrappers.borrow_mut().push(weak);
        *wrapper.tree.borrow_mut() = tree.clone();
        for child in node.children.borrow().iter() {
            move_to(cx, child, tree);
        }
    }

    fn new_tree(cx: &mut Context<'_>) -> (Object, WeakObject) {
        let tree = Tree {
            wrappers: RefCell::default(),
        };
        let object = cx.new_data_object(Rc::new(tree));
        let weak = cx.downgrade(&object);
        (object, weak)
    }

    let counter = drops.clone();
    let class = ClassBuilder::new("Node")
        .constructor(0, move |cx, new_target, _| {
            let node = Node::new();
            let (tree, weak_tree) = new_tree(cx);
            let wrapper = Wrapper {
                node: node.clone(),
                tree: RefCell::new(weak_tree),
                listeners: RefCell::default(),
                drops: counter.clone(),
            };
            let object = cx.construct_instance(new_target, Rc::new(wrapper))?;
            let weak = cx.downgrade(&object);
            *node.wrapper.borrow_mut() = Some(weak.clone());
            let tree: Rc<Tree> = cx.data(&tree).expect("it is a tree");
            tree.wrappers.borrow_mut().push(weak);
            Ok(object)
        })
        .method("append", 1, |cx, this, args| {
            let parent = cx.expect_data::<Wrapper>(this)?;
            let child = cx.expect_data::<Wrapper>(&args[0])?;
            *child.node.parent.borrow_mut() = Rc::downgrade(&parent.node);
            parent.node.children.borrow_mut().push(child.node.clone());
            let tree = parent.tree.borrow().clone();
            move_to(cx, &child.node, &tree);
            Ok(args[0].clone())
        })
        .method("remove", 0, |cx, this, _| {
            let node = cx.expect_data::<Wrapper>(this)?.node.clone();
            if let Some(parent) = node.parent.take().upgrade() {
                let mut children = parent.children.borrow_mut();
                children.retain(|child| !Rc::ptr_eq(child, &node));
            }
            let (_tree, weak) = new_tree(cx);
            move_to(cx, &node, &weak);
            Ok(Value::Undefined)
        })
        .getter("parent", |cx, this| {
            let node = cx.expect_data::<Wrapper>(this)?.node.clone();
            let parent = node.parent.borrow().upgrade();
            Ok(wrapper_of(cx, parent))
        })
        .getter("child", |cx, this| {
            let node = cx.expect_data::<Wrapper>(this)?.node.clone();
            let child = node.children.borrow().first().cloned();
            Ok(wrapper_of(cx, child))
        })
        .method("listen", 1, |cx, this, args| {
            let Value::Function(listener) = &args[0] else {
                return Err(Exception::type_error("a listener is a function"));
            };
            let listener = cx.downgrade(listener);
            let wrapper = cx.expect_data::<Wrapper>(this)?;
            wrapper.listeners.borrow_mut().push(listener);
            Ok(Value::Undefined)
        })
        .method("fire", 0, |cx, this, _| {
            let wrapper = cx.expect_data::<Wrapper>(this)?;
            let listeners = wrapper.listeners.borrow().clone();
            for listener in listeners {
                let listener = cx.upgrade(&listener).expect("the wrapper keeps it");
                cx.call(&listener, this.clone(), &[])?;
            }
            Ok(Value::Undefined)
        });
    runtime
        .enter(|cx| define_class(cx, class).map(drop))
        .unwrap();
    (runtime, drops)
}

/// Makes enough garbage for several collections. With GC stress, a few objects do.
fn churn() -> String {
    let has_stress = std::env::var_os("PWJS_GC_STRESS").is_some();
    let count = if has_stress { 300 } else { 300_000 };
    format!("for (let i = 0; i < {count}; i++) churn = {{ i, list: [i] }};")
}

#[test]
fn trees_keep_their_wrappers() {
    let (mut runtime, drops) = runtime_with_nodes();
    runtime
        .eval(
            "var churn, log = [], root = new Node;
            (() => {
                const child = root.append(new Node), leaf = child.append(new Node);
                leaf.note = { text: 'kept' };
                leaf.listen(function () { log.push(this.note.text, this.parent === child) });
            })()",
        )
        .unwrap();
    runtime.eval(&churn()).unwrap();
    runtime.collect_garbage();
    // The parent is old by now, and this node is new.
    runtime
        .eval("(() => { const late = root.child.child.append(new Node); late.note = 'late' })()")
        .unwrap();
    runtime.eval(&churn()).unwrap();
    let source = "root.child.child.fire();
        log.join() + root.child.child.child.note + (root.child === root.child)";
    assert_eq!(eval_string(&mut runtime, source), "kept,truelatetrue");
    assert_eq!(drops.get(), 0);

    // One of the removed nodes is enough to keep all of them.
    runtime
        .eval("var held = root.child.child; root.child.remove(); root = null")
        .unwrap();
    runtime.eval(&churn()).unwrap();
    runtime.collect_garbage();
    assert_eq!(drops.get(), 1);
    let source = "held.parent.child === held && held.note.text + held.child.note";
    assert_eq!(eval_string(&mut runtime, source), "keptlate");
    runtime.eval("held = null").unwrap();
    runtime.collect_garbage();
    assert_eq!(drops.get(), 4);
}

#[test]
fn weak_objects_become_empty() {
    let mut runtime = Runtime::new();
    let (kept, weak, lost) = runtime
        .enter(|cx| {
            let (kept, lost) = (cx.new_object(), cx.new_object());
            let weak = cx.downgrade(&kept);
            assert_eq!(cx.upgrade(&weak), Some(kept.clone()));
            Ok((kept, weak, cx.downgrade(&lost)))
        })
        .unwrap();
    runtime.collect_garbage();
    assert!(!weak.is_empty() && weak.is_same(&weak.clone()));
    assert!(lost.is_empty() && !lost.is_same(&lost.clone()));
    assert_eq!(runtime.enter(|cx| Ok(cx.upgrade(&lost))), Ok(None));
    drop(kept);
    runtime.collect_garbage();
    assert!(weak.is_empty());
}

/// Refers to an object, but does not report it.
struct Forgetful(WeakObject);

impl HostData for Forgetful {}

#[test]
fn forgotten_references_are_harmless() {
    let mut runtime = Runtime::new();
    let object = runtime
        .enter(|cx| {
            let lost = cx.new_object();
            let lost = cx.downgrade(&lost);
            Ok(cx.new_data_object(Rc::new(Forgetful(lost))))
        })
        .unwrap();
    runtime.collect_garbage();
    let is_empty = runtime.enter(|cx| Ok(cx.data::<Forgetful>(&object).unwrap().0.is_empty()));
    assert_eq!(is_empty, Ok(true));
}

struct Panics {
    in_trace: Rc<Cell<bool>>,
}

impl HostData for Panics {
    fn trace(&self, _: &mut Tracer<'_, '_>) {
        assert!(!self.in_trace.take(), "in trace");
    }
}

impl Drop for Panics {
    fn drop(&mut self) {
        panic!("in drop");
    }
}

#[test]
fn panics_wait_for_the_collection() {
    let mut runtime = Runtime::new();
    let in_trace = Rc::new(Cell::new(false));
    runtime
        .enter(|cx| {
            let data = Panics {
                in_trace: in_trace.clone(),
            };
            let object = cx.new_data_object(Rc::new(data));
            let global = cx.global();
            cx.set(&global, "object", object)
        })
        .unwrap();
    runtime.eval("var done = 0, churn").unwrap();
    // With GC stress, there were collections before this.
    in_trace.set(true);
    // It happens somewhere inside, and comes out at the end.
    let source = format!("{} done = 1", churn());
    let result = catch_unwind(AssertUnwindSafe(|| runtime.eval(&source)));
    let panic = result.unwrap_err();
    assert_eq!(panic.downcast_ref(), Some(&"in trace"));
    assert_eq!(eval_string(&mut runtime, "done + typeof object"), "1object");
    let result = catch_unwind(AssertUnwindSafe(|| {
        runtime.eval("object = null").unwrap();
        runtime.collect_garbage();
    }));
    assert_eq!(result.unwrap_err().downcast_ref(), Some(&"in drop"));
    runtime.collect_garbage();
    assert_eq!(eval_string(&mut runtime, "done"), "1");
}

#[test]
#[should_panic(expected = "another runtime")]
fn weak_objects_belong_to_one_runtime() {
    let weak = Runtime::new()
        .enter(|cx| {
            let object = cx.new_object();
            Ok(cx.downgrade(&object))
        })
        .unwrap();
    let _ = Runtime::new().enter(|cx| Ok(cx.upgrade(&weak)));
}

#[test]
fn symbols_are_keys() {
    let mut runtime = Runtime::new();
    let Value::Symbol(symbol) = runtime.eval("var s = Symbol('s'); s").unwrap() else {
        panic!("it is a symbol");
    };
    runtime
        .enter(|cx| {
            let global = cx.global();
            cx.set(&global, &symbol, 5)?;
            assert_eq!(cx.get(&global, &symbol)?, Value::Number(5.0));
            Ok(())
        })
        .unwrap();
    assert_eq!(eval_string(&mut runtime, "globalThis[s]"), "5");
}

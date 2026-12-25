//! The part of `$262` that starts other threads, each with a runtime of its own:
//! <https://github.com/tc39/test262/blob/main/INTERPRETING.md>

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pwjs::{Context, Exception, Interrupt, Runtime, SharedBuffer, Value};

/// The threads of one test. Ends them when dropped.
pub struct Agents(Rc<RefCell<State>>);

struct State {
    threads: Vec<Agent>,
    reports: Arc<Mutex<VecDeque<String>>>,
    start: Instant,
}

struct Agent {
    thread: JoinHandle<()>,
    interrupt: Interrupt,
    broadcasts: Sender<SharedBuffer>,
    /// Gets a message for each broadcast that the agent received.
    received: Receiver<()>,
}

/// How long an agent may take before the test goes on without it.
const PATIENCE: Duration = Duration::from_secs(5);

type HostFunction = fn(&mut Context<'_>, &mut State, &[Value]) -> Result<Value, Exception>;

impl Agents {
    /// Defines the global `agent`.
    pub fn new(runtime: &mut Runtime) -> Self {
        let state = Rc::new(RefCell::new(State {
            threads: Vec::new(),
            reports: Arc::default(),
            start: Instant::now(),
        }));
        let functions: [(&str, HostFunction); 5] = [
            ("broadcast", |cx, state, args| {
                let Some(Value::Object(object)) = args.first() else {
                    return Err("`broadcast` needs a buffer".into());
                };
                let Some(buffer) = cx.shared_buffer(object) else {
                    return Err("`broadcast` needs a shared buffer".into());
                };
                for agent in &state.threads {
                    // Fails if the agent has ended, which is fine.
                    let _ = agent.broadcasts.send(buffer.clone());
                }
                for agent in &state.threads {
                    let _ = agent.received.recv_timeout(PATIENCE);
                }
                Ok(Value::Undefined)
            }),
            ("getReport", |_, state, _| {
                let report = state.reports.lock().expect("no thread panics").pop_front();
                Ok(report.map_or(Value::Null, Value::String))
            }),
            ("monotonicNow", |_, state, _| {
                Ok(Value::Number(state.start.elapsed().as_secs_f64() * 1000.0))
            }),
            ("sleep", |_, _, args| {
                sleep(args);
                Ok(Value::Undefined)
            }),
            ("start", |_, state, args| {
                let source = args.first().map(Value::to_string).unwrap_or_default();
                let agent = Agent::start(source, state.reports.clone(), state.start);
                state.threads.push(agent);
                Ok(Value::Undefined)
            }),
        ];
        let defined = runtime.enter(|cx| {
            let agent = cx.new_object();
            for (name, call) in functions {
                let state = state.clone();
                let function = cx.new_function(name, move |cx, args| {
                    call(cx, &mut state.borrow_mut(), args)
                });
                cx.set(&agent, name, function)?;
            }
            let global = cx.global();
            cx.set(&global, "agent", agent)
        });
        defined.expect("nothing here can throw");
        Self(state)
    }
}

impl Drop for Agents {
    fn drop(&mut self) {
        for agent in self.0.borrow_mut().threads.drain(..) {
            // Also ends waiting for a broadcast.
            drop(agent.broadcasts);
            agent.interrupt.interrupt();
            let _ = agent.thread.join();
        }
    }
}

fn sleep(args: &[Value]) {
    if let Some(Value::Number(ms)) = args.first() {
        let time = Duration::try_from_secs_f64(ms / 1000.0).unwrap_or_default();
        std::thread::sleep(time.min(PATIENCE));
    }
}

impl Agent {
    fn start(source: String, reports: Arc<Mutex<VecDeque<String>>>, start: Instant) -> Self {
        let (broadcasts, messages) = channel();
        let (confirm, received) = channel();
        let (ready, handle) = channel();
        let thread = std::thread::spawn(move || {
            let mut runtime = Runtime::new();
            let _ = ready.send(runtime.interrupt_handle());
            run_agent(&mut runtime, &source, &reports, start, &messages, &confirm);
        });
        Self {
            thread,
            interrupt: handle.recv().expect("the thread sends it first"),
            broadcasts,
            received,
        }
    }
}

fn run_agent(
    runtime: &mut Runtime,
    source: &str,
    reports: &Arc<Mutex<VecDeque<String>>>,
    start: Instant,
    messages: &Receiver<SharedBuffer>,
    confirm: &Sender<()>,
) {
    let callback = Rc::new(RefCell::new(None));
    let receiver = callback.clone();
    let add_report = {
        let reports = reports.clone();
        move |report: String| reports.lock().expect("no thread panics").push_back(report)
    };
    let add = add_report.clone();
    let defined = runtime.enter(|cx| {
        let agent = cx.new_object();
        let functions = [
            cx.new_function("receiveBroadcast", move |_, args| {
                if let Some(Value::Function(function)) = args.first() {
                    *receiver.borrow_mut() = Some(function.clone());
                }
                Ok(Value::Undefined)
            }),
            cx.new_function("report", move |cx, args| {
                add(cx.to_string(args.first().unwrap_or(&Value::Undefined))?);
                Ok(Value::Undefined)
            }),
            cx.new_function("sleep", |_, args| {
                sleep(args);
                Ok(Value::Undefined)
            }),
            cx.new_function("leaving", |_, _| Ok(Value::Undefined)),
            cx.new_function("monotonicNow", move |_, _| {
                Ok(Value::Number(start.elapsed().as_secs_f64() * 1000.0))
            }),
        ];
        for function in functions {
            let name = function.name().to_owned();
            cx.set(&agent, &name, function)?;
        }
        let (global, host) = (cx.global(), cx.new_object());
        cx.set(&host, "agent", agent)?;
        cx.set(&global, "$262", host)
    });
    defined.expect("nothing here can throw");
    let mut result = runtime.eval(source).map(drop);
    // The callback can ask for the next broadcast.
    while result.is_ok() {
        let Some(function) = callback.borrow_mut().take() else {
            return;
        };
        let Ok(buffer) = messages.recv() else {
            return;
        };
        let _ = confirm.send(());
        result = runtime.enter(|cx| {
            let buffer = cx.new_shared_buffer(&buffer);
            cx.call(&function, (), &[buffer.into()]).map(drop)
        });
    }
    if let Err(error) = result {
        // So that the test fails with a reason instead of waiting.
        add_report(format!("the agent failed: {error}"));
    }
}

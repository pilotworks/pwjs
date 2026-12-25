//! Global variables.
//!
//! One table holds both the declarations of all scripts and the properties of
//! the global object. It splits up once there are objects, in milestone M2.

use std::collections::HashMap;

use crate::error::ErrorKind;
use crate::value::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlobalState {
    Missing,
    /// A property of the global object.
    Property {
        writable: bool,
        deletable: bool,
    },
    Let,
    Const,
}

pub(crate) struct Global {
    pub state: GlobalState,
    /// Empty while uninitialized.
    pub value: Value,
}

#[derive(Default)]
pub(crate) struct Globals {
    indices: HashMap<Box<[u16]>, u32>,
    globals: Vec<Global>,
}

type Failure = (ErrorKind, &'static str);

impl Globals {
    /// Returns the index for `name`, which stays the same from then on.
    pub fn index_of(&mut self, name: &[u16]) -> u32 {
        if let Some(index) = self.indices.get(name) {
            return *index;
        }
        let index = self.globals.len() as u32;
        self.globals.push(Global {
            state: GlobalState::Missing,
            value: Value::UNDEFINED,
        });
        self.indices.insert(name.into(), index);
        index
    }

    pub fn get(&self, index: u32) -> &Global {
        &self.globals[index as usize]
    }

    pub fn get_mut(&mut self, index: u32) -> &mut Global {
        &mut self.globals[index as usize]
    }

    /// Checks whether a script may declare this name with `var`, or as a
    /// function.
    pub fn check_var(&self, index: u32, is_function: bool) -> Result<(), Failure> {
        match self.get(index).state {
            GlobalState::Let | GlobalState::Const => {
                Err((ErrorKind::SyntaxError, "is already declared"))
            }
            GlobalState::Property {
                writable: false, ..
            } if is_function => Err((ErrorKind::TypeError, "cannot be redefined")),
            _ => Ok(()),
        }
    }

    /// Checks whether a script may declare this name with `let` or `const`.
    pub fn check_lexical(&self, index: u32) -> Result<(), Failure> {
        match self.get(index).state {
            GlobalState::Missing
            | GlobalState::Property {
                deletable: true, ..
            } => Ok(()),
            _ => Err((ErrorKind::SyntaxError, "is already declared")),
        }
    }

    pub fn declare_var(&mut self, index: u32) {
        let global = self.get_mut(index);
        // Keeps the value of an existing one.
        if global.state == GlobalState::Missing {
            *global = Global {
                state: GlobalState::Property {
                    writable: true,
                    deletable: false,
                },
                value: Value::UNDEFINED,
            };
        }
    }

    pub fn declare_lexical(&mut self, index: u32, constant: bool) {
        let state = if constant {
            GlobalState::Const
        } else {
            GlobalState::Let
        };
        let value = Value::EMPTY;
        *self.get_mut(index) = Global { state, value };
    }

    /// Returns whether the variable is gone.
    pub fn delete(&mut self, index: u32) -> bool {
        let global = self.get_mut(index);
        match global.state {
            GlobalState::Missing => true,
            GlobalState::Property {
                deletable: true, ..
            } => {
                global.state = GlobalState::Missing;
                global.value = Value::UNDEFINED;
                true
            }
            _ => false,
        }
    }
}

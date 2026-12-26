//! `import` and `export`: <https://tc39.es/ecma262/#sec-modules>

use super::*;

/// Parses `source` as a module.
///
/// [`analyze_module`](crate::scope::analyze_module) reports conflicting declarations and
/// exports.
pub fn parse_module<'a>(arena: &'a Arena, source: &'a str) -> Result<Module<'a>> {
    stack::enter(|| {
        let mut parser = Parser::with_lexer(arena, Lexer::for_module(source)?, source)?;
        parser.is_module = true;
        parser.context.strict = true;
        // For `await` at the top level.
        parser.context.flow = Flow::Async;
        let mut body = Vec::new();
        while !parser.at(T::Eof) {
            body.push(parser.parse_module_item()?);
        }
        let program = Program {
            body: arena.alloc_slice(&body),
            strict: true,
        };
        let has_await = parser.has_top_level_await;
        Ok(Module { program, has_await })
    })
}

impl<'a> Parser<'a> {
    fn parse_module_item(&mut self) -> Result<Stmt<'a>> {
        let start = self.current.span.start;
        let kind = match self.current.kind {
            T::Import if !matches!(self.peek()?.kind, T::LParen | T::Dot) => {
                StmtKind::Import(self.parse_import()?)
            }
            T::Export => StmtKind::Export(self.parse_export()?),
            T::At => {
                let decorators = self.parse_decorators()?;
                self.pending_decorators = decorators;
                if !self.at(T::Export) {
                    // The class itself takes them.
                    let class = self.nested(|p| p.parse_class(true))?;
                    let span = self.span_from(start);
                    let class = self.arena.alloc(Class { span, ..*class });
                    let kind = StmtKind::Class(class);
                    return Ok(Stmt { kind, span });
                }
                let export = self.parse_export()?;
                // Something else than a class was exported.
                if let Some(first) = std::mem::take(&mut self.pending_decorators).first() {
                    return Err(error_at(first.span, ParseErrorKind::InvalidDecorator));
                }
                StmtKind::Export(export)
            }
            _ => return self.parse_statement_list_item(),
        };
        let span = self.span_from(start);
        Ok(Stmt { kind, span })
    }

    fn parse_import(&mut self) -> Result<&'a ImportDecl<'a>> {
        self.advance()?;
        let mut bindings = Vec::new();
        let phase = self.import_phase()?;
        if phase == ImportPhase::Source {
            self.advance()?;
            bindings.push(ImportBinding {
                imported: None,
                local: self.parse_binding()?,
            });
            self.expect_word("from")?;
        } else if !self.at(T::String) {
            if phase == ImportPhase::Defer {
                self.advance()?;
            }
            let mut is_done = false;
            if !matches!(self.current.kind, T::Star | T::LBrace) {
                bindings.push(ImportBinding {
                    imported: Some("default"),
                    local: self.parse_binding()?,
                });
                is_done = !self.eat(T::Comma)?;
            }
            if is_done {
            } else if self.eat(T::Star)? {
                self.expect_word("as")?;
                bindings.push(ImportBinding {
                    imported: None,
                    local: self.parse_binding()?,
                });
            } else {
                self.expect(T::LBrace, "`{` or `*`")?;
                while !self.at(T::RBrace) {
                    // Only a name on its own can also be the name of the variable.
                    let is_name = self.at(T::Identifier) && {
                        let next = self.peek()?;
                        matches!(next.kind, T::Comma | T::RBrace)
                    };
                    let binding = if is_name {
                        let local = self.parse_binding()?;
                        let imported = Some(local.name);
                        ImportBinding { imported, local }
                    } else {
                        let imported = Some(self.parse_module_name()?.name);
                        self.expect_word("as")?;
                        let local = self.parse_binding()?;
                        ImportBinding { imported, local }
                    };
                    bindings.push(binding);
                    if !self.at(T::RBrace) {
                        self.expect(T::Comma, "`,` or `}`")?;
                    }
                }
                self.advance()?;
            }
            self.expect_word("from")?;
        }
        let from = ModuleRequest {
            phase,
            ..self.parse_module_request()?
        };
        self.expect_semicolon()?;
        Ok(self.arena.alloc(ImportDecl {
            from,
            bindings: self.arena.alloc_slice(&bindings),
        }))
    }

    /// Whether there is a word for a phase after `import`, which can also be the name of a
    /// variable.
    fn import_phase(&self) -> Result<ImportPhase> {
        let mut lexer = self.lexer.clone();
        if self.at_word("defer") && lexer.next_token()?.kind == T::Star {
            return Ok(ImportPhase::Defer);
        }
        if self.at_word("source") {
            let mut lexer = self.lexer.clone();
            let next = lexer.next_token()?;
            // `import source from "a"` imports the default export.
            if next.kind == T::Identifier
                && (!is_word(&next, "from") || is_word(&lexer.next_token()?, "from"))
            {
                return Ok(ImportPhase::Source);
            }
        }
        Ok(ImportPhase::Evaluation)
    }

    fn expect_word(&mut self, word: &'static str) -> Result<()> {
        if !self.at_word(word) {
            return Err(self.unexpected(Some(match word {
                "as" => "`as`",
                _ => "`from`",
            })));
        }
        self.advance()?;
        Ok(())
    }

    /// Reads a string that must not have half of a surrogate pair.
    fn parse_well_formed_string(&mut self) -> Result<Ident<'a>> {
        let token = self.advance()?;
        let TokenValue::String { value, .. } = token.value else {
            return Err(error_at(token.span, ParseErrorKind::InvalidModuleName));
        };
        let name = String::from_utf16(&value);
        let name = name.map_err(|_| error_at(token.span, ParseErrorKind::InvalidModuleName))?;
        Ok(Ident {
            name: self.arena.alloc_str(&name),
            span: token.span,
        })
    }

    /// Reads the name that another module sees, which can be any word or a string.
    fn parse_module_name(&mut self) -> Result<Ident<'a>> {
        if self.at(T::String) {
            return self.parse_well_formed_string();
        }
        self.parse_property_name()
    }

    /// Reads the name of a module with its attributes.
    fn parse_module_request(&mut self) -> Result<ModuleRequest<'a>> {
        if !self.at(T::String) {
            return Err(self.unexpected(Some("the name of a module")));
        }
        let Ident { name, span } = self.parse_well_formed_string()?;
        let mut attributes: Vec<(&str, &str)> = Vec::new();
        if self.eat(T::With)? {
            self.expect(T::LBrace, "`{`")?;
            while !self.at(T::RBrace) {
                let key = self.parse_module_name()?;
                self.expect(T::Colon, "`:`")?;
                if !self.at(T::String) {
                    return Err(self.unexpected(Some("a string")));
                }
                let value = self.parse_well_formed_string()?;
                if attributes.iter().any(|(other, _)| *other == key.name) {
                    return Err(error_at(key.span, ParseErrorKind::DuplicateAttribute));
                }
                attributes.push((key.name, value.name));
                if !self.at(T::RBrace) {
                    self.expect(T::Comma, "`,` or `}`")?;
                }
            }
            self.advance()?;
        }
        Ok(ModuleRequest {
            specifier: name,
            attributes: self.arena.alloc_slice(&attributes),
            phase: ImportPhase::Evaluation,
            span,
        })
    }

    fn parse_export(&mut self) -> Result<&'a ExportDecl<'a>> {
        self.advance()?;
        let export = match self.current.kind {
            T::Star => {
                self.advance()?;
                let mut name = None;
                if self.at_word("as") {
                    self.advance()?;
                    name = Some(self.parse_module_name()?);
                }
                self.expect_word("from")?;
                let from = self.parse_module_request()?;
                self.expect_semicolon()?;
                ExportDecl::All { name, from }
            }
            T::LBrace => self.parse_export_names()?,
            T::Default => self.parse_export_default()?,
            T::Var | T::Const | T::Function | T::Class | T::At => {
                self.parse_exported_declaration()?
            }
            T::Identifier if self.at_async_function()? || self.at_let_declaration()? => {
                self.parse_exported_declaration()?
            }
            _ => return Err(self.unexpected(Some("a declaration"))),
        };
        Ok(self.arena.alloc(export))
    }

    fn parse_exported_declaration(&mut self) -> Result<ExportDecl<'a>> {
        let stmt = self.parse_statement_list_item()?;
        Ok(ExportDecl::Declaration(self.arena.alloc(stmt)))
    }

    fn parse_export_names(&mut self) -> Result<ExportDecl<'a>> {
        self.advance()?;
        let mut names = Vec::new();
        // The first one that cannot be a variable, which is fine if this has a `from`.
        let mut not_a_variable = None;
        while !self.at(T::RBrace) {
            let is_variable = self.at(T::Identifier);
            let local = self.parse_module_name()?;
            if !is_variable || check_not_strict_reserved(local).is_err() || local.name == "await" {
                not_a_variable.get_or_insert(local.span);
            }
            let mut exported = local;
            if self.at_word("as") {
                self.advance()?;
                exported = self.parse_module_name()?;
            }
            names.push(ExportName { local, exported });
            if !self.at(T::RBrace) {
                self.expect(T::Comma, "`,` or `}`")?;
            }
        }
        self.advance()?;
        let names = self.arena.alloc_slice(&names);
        if self.at_word("from") {
            self.advance()?;
            let from = self.parse_module_request()?;
            self.expect_semicolon()?;
            return Ok(ExportDecl::From { names, from });
        }
        if let Some(span) = not_a_variable {
            return Err(error_at(span, ParseErrorKind::InvalidExport));
        }
        self.expect_semicolon()?;
        Ok(ExportDecl::Names(names))
    }

    fn parse_export_default(&mut self) -> Result<ExportDecl<'a>> {
        let span = self.advance()?.span;
        // No other variable can have this name.
        let name = Ident {
            name: DEFAULT_EXPORT,
            span,
        };
        let start = self.current.span.start;
        let is_async = self.at_async_function()?;
        if is_async || self.at(T::Function) {
            let function = self.nested(|p| p.parse_function(true, false))?;
            if function.name.is_none() {
                return Ok(ExportDecl::DefaultFunction { name, function });
            }
            let kind = StmtKind::Function(function);
            let span = self.span_from(start);
            let stmt = self.arena.alloc(Stmt { kind, span });
            return Ok(ExportDecl::DefaultDeclaration(stmt));
        }
        if self.at(T::Class) || self.at(T::At) {
            // The name is optional, as in an expression.
            let class = self.nested(|p| p.parse_class(false))?;
            let span = self.span_from(start);
            if class.name.is_some() {
                let kind = StmtKind::Class(class);
                let stmt = self.arena.alloc(Stmt { kind, span });
                return Ok(ExportDecl::DefaultDeclaration(stmt));
            }
            let kind = ExprKind::Class(class);
            let value = Expr { kind, span };
            return Ok(ExportDecl::DefaultValue { name, value });
        }
        let value = self.parse_assignment()?;
        self.expect_semicolon()?;
        Ok(ExportDecl::DefaultValue { name, value })
    }

    /// Parses `import(...)`, `import.defer(...)`, `import.source(...)` or `import.meta`.
    pub(super) fn parse_import_expression(&mut self) -> Result<ExprKind<'a>> {
        let start = self.advance()?.span;
        let mut phase = ImportPhase::Evaluation;
        if self.eat(T::Dot)? {
            if self.at_word("meta") {
                self.advance()?;
                if !self.is_module {
                    return Err(error_at(start, ParseErrorKind::ModuleSyntaxInScript));
                }
                return Ok(ExprKind::ImportMeta);
            }
            phase = if self.at_word("defer") {
                ImportPhase::Defer
            } else if self.at_word("source") {
                ImportPhase::Source
            } else {
                return Err(self.unexpected(Some("`meta`, `defer` or `source`")));
            };
            self.advance()?;
            if !self.at(T::LParen) {
                return Err(self.unexpected(Some("`(`")));
            }
        }
        if !self.at(T::LParen) {
            return Err(error_at(start, ParseErrorKind::ModuleSyntaxInScript));
        }
        self.advance()?;
        let mut args = Vec::new();
        while !self.at(T::RParen) && args.len() < 2 {
            args.push(self.with_in(Self::parse_assignment)?);
            if !self.at(T::RParen) {
                self.expect(T::Comma, "`,` or `)`")?;
            }
        }
        if args.is_empty() || !self.at(T::RParen) {
            return Err(self.unexpected(Some("one or two arguments")));
        }
        self.advance()?;
        Ok(ExprKind::ImportCall(self.arena.alloc_slice(&args), phase))
    }
}

use crate::errors::{Issue, Result, Span, WfError};
use crate::twl::ast::{
    ContainerBody, EdgeDecl, EntryExpr, FanoutDecl, FieldType, FileAst, ImportDecl, InputBindingDecl, NodeDecl,
    RequestDecl, TemplateDecl, TemplateParam, UseDecl, UseExitEdge, ValueExpr, WorkflowDecl,
};
use crate::twl::lexer::{Token, TokenKind, tokenize};
use std::collections::{BTreeMap, BTreeSet};

pub fn parse_source(file: &str, src: &str) -> Result<FileAst> {
    let tokens = tokenize(file, src)?;
    Parser::new(tokens).parse_file()
}

pub(crate) struct Parser {
    pub(crate) tokens: Vec<Token>,
    pub(crate) pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    pub(crate) fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| self.tokens.last().expect("eof token"))
    }

    pub(crate) fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    pub(crate) fn peek_next_kind(&self) -> Option<&TokenKind> {
        self.tokens.get(self.pos + 1).map(|t| &t.kind)
    }

    pub(crate) fn syntax_err(&self, span: Span, msg: impl Into<String>) -> WfError {
        let d = msg.into();
        WfError::validation(
            format!("TWL syntax error at {span}: {d}"),
            vec![Issue::with_span("syntax-error", span.to_string(), d, span)],
        )
    }

    pub(crate) fn expect_kind(&mut self, expected: &TokenKind, label: &str) -> Result<Span> {
        let tok = self.peek().clone();
        if &tok.kind == expected {
            self.pos += 1;
            Ok(tok.span)
        } else {
            Err(self.syntax_err(tok.span, format!("expected '{label}'")))
        }
    }

    pub(crate) fn expect_keyword(&mut self, kw: &str) -> Result<Span> {
        let tok = self.peek().clone();
        if matches!(&tok.kind, TokenKind::Ident(s) if s == kw) {
            self.pos += 1;
            Ok(tok.span)
        } else {
            Err(self.syntax_err(tok.span, format!("expected keyword '{kw}'")))
        }
    }

    pub(crate) fn expect_ident(&mut self) -> Result<(String, Span)> {
        let tok = self.peek().clone();
        if let TokenKind::Ident(s) = tok.kind {
            self.pos += 1;
            Ok((s, tok.span))
        } else {
            Err(self.syntax_err(tok.span, "expected identifier"))
        }
    }

    pub(crate) fn expect_string(&mut self) -> Result<(String, Span)> {
        let tok = self.peek().clone();
        if let TokenKind::String(s) = tok.kind {
            self.pos += 1;
            Ok((s, tok.span))
        } else {
            Err(self.syntax_err(tok.span, "expected string literal"))
        }
    }

    pub(crate) fn expect_u64(&mut self) -> Result<(u64, Span)> {
        let tok = self.peek().clone();
        if let TokenKind::Int(v) = tok.kind
            && v >= 0
        {
            self.pos += 1;
            return Ok((v as u64, tok.span));
        }
        Err(self.syntax_err(tok.span, "expected non-negative integer"))
    }

    pub(crate) fn parse_dotted_path(&mut self) -> Result<String> {
        let (mut path, _) = self.expect_ident()?;
        while self.peek_kind() == &TokenKind::Dot {
            self.pos += 1;
            let (seg, _) = self.expect_ident()?;
            path.push('.');
            path.push_str(&seg);
        }
        Ok(path)
    }

    fn parse_file(&mut self) -> Result<FileAst> {
        let mut imports = Vec::new();
        let mut templates = Vec::new();
        let mut workflows = Vec::new();
        while self.peek_kind() != &TokenKind::Eof {
            let (kw, span) = self.expect_ident()?;
            match kw.as_str() {
                "import" => imports.push(self.parse_import(span)?),
                "template" => templates.push(self.parse_template(span)?),
                "workflow" => workflows.push(self.parse_workflow(span)?),
                _ => {
                    return Err(self.issue_err(
                        "unknown-field",
                        &kw,
                        format!("unexpected top-level declaration '{kw}' (expected import, template, or workflow)"),
                        span,
                    ));
                }
            }
        }
        Ok(FileAst { imports, templates, workflows })
    }

    fn parse_import(&mut self, span: Span) -> Result<ImportDecl> {
        let (path, _) = self.expect_string()?;
        self.expect_keyword("as")?;
        let (alias, _) = self.expect_ident()?;
        Ok(ImportDecl { path, alias, span })
    }

    fn parse_template(&mut self, span: Span) -> Result<TemplateDecl> {
        let (name, _) = self.expect_ident()?;
        self.expect_kind(&TokenKind::LParen, "(")?;
        let mut params = Vec::new();
        while self.peek_kind() != &TokenKind::RParen {
            let (pname, pspan) = self.expect_ident()?;
            let default = if self.peek_kind() == &TokenKind::Eq {
                self.pos += 1;
                Some(self.parse_value()?)
            } else {
                None
            };
            params.push(TemplateParam { name: pname, default, span: pspan });
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen, ")")?;
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut body = ContainerBody::default();
        while self.peek_kind() != &TokenKind::RBrace {
            let (kw, kspan) = self.expect_ident()?;
            self.parse_container_item(&kw, kspan, &mut body)?;
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(TemplateDecl { name, params, body, span })
    }

    fn parse_workflow(&mut self, span: Span) -> Result<WorkflowDecl> {
        let (id, _) = self.expect_string()?;
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut runs_dir = None;
        let mut budget = None;
        let mut request = None;
        let mut body = ContainerBody::default();
        while self.peek_kind() != &TokenKind::RBrace {
            let (kw, kspan) = self.expect_ident()?;
            match kw.as_str() {
                "runs_dir" => {
                    self.expect_kind(&TokenKind::Eq, "=")?;
                    runs_dir = Some(self.expect_string()?.0);
                }
                "budget" => {
                    self.expect_kind(&TokenKind::Eq, "=")?;
                    budget = Some(self.expect_u64()?.0);
                }
                "request" => {
                    if request.is_some() {
                        return Err(self.issue_err("duplicate-field", "request", "duplicate request block", kspan));
                    }
                    request = Some(self.parse_request(kspan)?);
                }
                _ => self.parse_container_item(&kw, kspan, &mut body)?,
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(WorkflowDecl { id, runs_dir, budget, request, body, span })
    }

    fn parse_container_item(&mut self, kw: &str, span: Span, body: &mut ContainerBody) -> Result<()> {
        match kw {
            "entry" => {
                if body.entry.is_some() {
                    return Err(self.issue_err("duplicate-field", "entry", "duplicate entry attribute", span));
                }
                self.expect_kind(&TokenKind::Eq, "=")?;
                body.entry = Some(self.parse_entry_expr(span)?);
            }
            "node" => body.nodes.push(self.parse_node(span)?),
            "fanout" => body.fanouts.push(self.parse_fanout(span)?),
            "use" => body.uses.push(self.parse_use(span)?),
            "on" => body.exit_edges.push(self.parse_use_exit_edge(span)?),
            "meta" => {
                let extra = self.parse_meta_block()?;
                body.meta.extend(extra);
            }
            _ => {
                return Err(self.issue_err("unknown-field", kw, format!("undeclared field '{kw}' in container"), span));
            }
        }
        Ok(())
    }

    fn parse_entry_expr(&mut self, span: Span) -> Result<EntryExpr> {
        let mut targets = Vec::new();
        if self.peek_kind() == &TokenKind::LBracket {
            self.pos += 1;
            while self.peek_kind() != &TokenKind::RBracket {
                targets.push(self.parse_dotted_path()?);
                if self.peek_kind() == &TokenKind::Comma {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            self.expect_kind(&TokenKind::RBracket, "]")?;
        } else {
            targets.push(self.parse_dotted_path()?);
        }
        Ok(EntryExpr { targets, span })
    }

    fn parse_request(&mut self, span: Span) -> Result<RequestDecl> {
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut req = RequestDecl { span: Some(span), ..Default::default() };
        while self.peek_kind() != &TokenKind::RBrace {
            let (kw, kspan) = self.expect_ident()?;
            match kw.as_str() {
                "required" => {
                    self.expect_kind(&TokenKind::Eq, "=")?;
                    req.required = self.parse_string_list()?;
                }
                "defaults" => req.defaults.extend(self.parse_meta_block()?),
                "types" => req.types.extend(self.parse_type_block()?),
                "meta" => req.meta.extend(self.parse_meta_block()?),
                _ => {
                    return Err(self.issue_err(
                        "unknown-field",
                        &kw,
                        format!("undeclared field '{kw}' in request"),
                        kspan,
                    ));
                }
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(req)
    }

    fn parse_string_list(&mut self) -> Result<Vec<String>> {
        self.expect_kind(&TokenKind::LBracket, "[")?;
        let mut out = Vec::new();
        while self.peek_kind() != &TokenKind::RBracket {
            out.push(self.expect_string()?.0);
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RBracket, "]")?;
        Ok(out)
    }

    fn parse_type_block(&mut self) -> Result<BTreeMap<String, FieldType>> {
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut map = BTreeMap::new();
        while self.peek_kind() != &TokenKind::RBrace {
            let (key, span) = self.expect_ident()?;
            self.expect_kind(&TokenKind::Colon, ":")?;
            let ty = self.parse_field_type()?;
            if map.insert(key.clone(), ty).is_some() {
                return Err(self.issue_err("duplicate-field", &key, format!("duplicate type '{key}'"), span));
            }
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(map)
    }

    fn parse_facts_block(
        &mut self,
        facts: &mut BTreeMap<String, FieldType>,
        optional_facts: &mut BTreeSet<String>,
    ) -> Result<()> {
        self.expect_kind(&TokenKind::LBrace, "{")?;
        while self.peek_kind() != &TokenKind::RBrace {
            let (key, span) = self.expect_ident()?;
            let is_optional = if self.peek_kind() == &TokenKind::Question {
                self.pos += 1;
                true
            } else {
                false
            };
            self.expect_kind(&TokenKind::Colon, ":")?;
            let ty = self.parse_field_type()?;
            if facts.insert(key.clone(), ty).is_some() {
                return Err(self.issue_err("duplicate-field", &key, format!("duplicate fact '{key}'"), span));
            }
            if is_optional {
                optional_facts.insert(key);
            }
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(())
    }

    fn parse_inputs_block(&mut self) -> Result<Vec<InputBindingDecl>> {
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut out = Vec::new();
        while self.peek_kind() != &TokenKind::RBrace {
            let (key, span) = self.expect_ident()?;
            self.expect_kind(&TokenKind::Eq, "=")?;
            let value = self.parse_value()?;
            out.push(InputBindingDecl { key, value, span });
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(out)
    }

    fn parse_node(&mut self, span: Span) -> Result<NodeDecl> {
        let (id, _) = self.expect_ident()?;
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut n = NodeDecl {
            id,
            execution: None,
            skill: None,
            goal: None,
            inputs: Vec::new(),
            outputs: None,
            read_scope: None,
            read_scope_from: None,
            write_scope: None,
            locks: None,
            readonly: None,
            distinct_from: None,
            max_visits: None,
            facts: BTreeMap::new(),
            optional_facts: BTreeSet::new(),
            edges: Vec::new(),
            meta: BTreeMap::new(),
            span,
        };
        while self.peek_kind() != &TokenKind::RBrace {
            let (kw, kspan) = self.expect_ident()?;
            self.parse_node_field(&kw, kspan, &mut n)?;
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(n)
    }

    fn parse_node_field(&mut self, kw: &str, span: Span, n: &mut NodeDecl) -> Result<()> {
        if self.parse_node_attr(kw, n)? || self.parse_node_block(kw, span.clone(), n)? {
            return Ok(());
        }
        Err(self.issue_err("unknown-field", kw, format!("undeclared field '{kw}' in node"), span))
    }

    fn parse_node_attr(&mut self, kw: &str, n: &mut NodeDecl) -> Result<bool> {
        let slot = match kw {
            "execution" => &mut n.execution,
            "skill" => &mut n.skill,
            "goal" => &mut n.goal,
            "outputs" => &mut n.outputs,
            "read_scope" => &mut n.read_scope,
            "read_scope_from" => &mut n.read_scope_from,
            "write_scope" => &mut n.write_scope,
            "locks" => &mut n.locks,
            "readonly" => &mut n.readonly,
            "distinct_from" => &mut n.distinct_from,
            "max_visits" => &mut n.max_visits,
            _ => return Ok(false),
        };
        self.set_attr(kw, slot)
    }

    fn parse_node_block(&mut self, kw: &str, span: Span, n: &mut NodeDecl) -> Result<bool> {
        match kw {
            "inputs" => n.inputs.extend(self.parse_inputs_block()?),
            "facts" => self.parse_facts_block(&mut n.facts, &mut n.optional_facts)?,
            "on" => n.edges.push(self.parse_edge(span)?),
            "meta" => n.meta.extend(self.parse_meta_block()?),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_fanout(&mut self, span: Span) -> Result<FanoutDecl> {
        let (id, _) = self.expect_ident()?;
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut f = FanoutDecl {
            id,
            items: None,
            join: None,
            execution: None,
            skill: None,
            goal: None,
            inputs: Vec::new(),
            outputs: None,
            read_scope: None,
            read_scope_from: None,
            write_scope: None,
            locks: None,
            readonly: None,
            distinct_from: None,
            max_visits: None,
            facts: BTreeMap::new(),
            optional_facts: BTreeSet::new(),
            edges: Vec::new(),
            meta: BTreeMap::new(),
            span,
        };
        while self.peek_kind() != &TokenKind::RBrace {
            let (kw, kspan) = self.expect_ident()?;
            self.parse_fanout_field(&kw, kspan, &mut f)?;
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(f)
    }

    fn parse_fanout_field(&mut self, kw: &str, span: Span, f: &mut FanoutDecl) -> Result<()> {
        if kw == "items" {
            self.expect_kind(&TokenKind::Eq, "=")?;
            f.items = Some(self.parse_expr()?);
            return Ok(());
        }
        if self.parse_fanout_attr(kw, f)? || self.parse_fanout_block(kw, span.clone(), f)? {
            return Ok(());
        }
        Err(self.issue_err("unknown-field", kw, format!("undeclared field '{kw}' in fanout"), span))
    }

    fn parse_fanout_attr(&mut self, kw: &str, f: &mut FanoutDecl) -> Result<bool> {
        let slot = match kw {
            "join" => &mut f.join,
            "execution" => &mut f.execution,
            "skill" => &mut f.skill,
            "goal" => &mut f.goal,
            "outputs" => &mut f.outputs,
            "read_scope" => &mut f.read_scope,
            "read_scope_from" => &mut f.read_scope_from,
            "write_scope" => &mut f.write_scope,
            "locks" => &mut f.locks,
            "readonly" => &mut f.readonly,
            "distinct_from" => &mut f.distinct_from,
            "max_visits" => &mut f.max_visits,
            _ => return Ok(false),
        };
        self.set_attr(kw, slot)
    }

    fn parse_fanout_block(&mut self, kw: &str, span: Span, f: &mut FanoutDecl) -> Result<bool> {
        match kw {
            "inputs" => f.inputs.extend(self.parse_inputs_block()?),
            "facts" => self.parse_facts_block(&mut f.facts, &mut f.optional_facts)?,
            "on" => f.edges.push(self.parse_edge(span)?),
            "meta" => f.meta.extend(self.parse_meta_block()?),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn set_attr(&mut self, kw: &str, slot: &mut Option<ValueExpr>) -> Result<bool> {
        if kw == "read_scope_from" && slot.is_some() {
            return Err(self.issue_err("duplicate-field", kw, "duplicate read_scope_from", self.peek().span.clone()));
        }
        *slot = Some(self.parse_eq_value()?);
        Ok(true)
    }

    fn parse_eq_value(&mut self) -> Result<ValueExpr> {
        self.expect_kind(&TokenKind::Eq, "=")?;
        self.parse_value()
    }

    fn parse_use(&mut self, span: Span) -> Result<UseDecl> {
        let (first, _) = self.expect_ident()?;
        let (module_alias, template_name) = if self.peek_kind() == &TokenKind::Dot {
            self.pos += 1;
            let (tmpl, _) = self.expect_ident()?;
            (Some(first), tmpl)
        } else {
            (None, first)
        };
        self.expect_keyword("as")?;
        let (alias, _) = self.expect_ident()?;
        let args = if self.peek_kind() == &TokenKind::LBrace { self.parse_meta_block()? } else { BTreeMap::new() };
        Ok(UseDecl { module_alias, template_name, alias, args, span })
    }

    fn parse_use_exit_edge(&mut self, span: Span) -> Result<UseExitEdge> {
        let (use_alias, _) = self.expect_ident()?;
        self.expect_kind(&TokenKind::Dot, ".")?;
        self.expect_keyword("exit")?;
        let condition = self.parse_optional_when()?;
        self.expect_kind(&TokenKind::Arrow, "->")?;
        let target = self.parse_edge_target()?;
        let cost = self.parse_optional_cost()?;
        Ok(UseExitEdge { use_alias, condition, target, cost, span })
    }

    fn parse_edge(&mut self, span: Span) -> Result<EdgeDecl> {
        let (outcome, _) = self.expect_string()?;
        let condition = self.parse_optional_when()?;
        self.expect_kind(&TokenKind::Arrow, "->")?;
        let target = self.parse_edge_target()?;
        let cost = self.parse_optional_cost()?;
        Ok(EdgeDecl { outcome, condition, target, cost, span })
    }

    fn parse_optional_when(&mut self) -> Result<Option<crate::twl::ast::Expr>> {
        if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "when") {
            self.pos += 1;
            return Ok(Some(self.parse_expr()?));
        }
        Ok(None)
    }
}

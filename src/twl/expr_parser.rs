use crate::errors::{Issue, Result, Span, WfError};
use crate::twl::ast::{BinaryOp, EdgeTargetAst, Expr, FieldType, ValueExpr};
use crate::twl::lexer::TokenKind;
use crate::twl::parser::Parser;
use std::collections::BTreeMap;

impl Parser {
    pub(crate) fn parse_value(&mut self) -> Result<ValueExpr> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::String(s) => {
                self.pos += 1;
                Ok(ValueExpr::String(s))
            }
            TokenKind::Int(i) => {
                self.pos += 1;
                Ok(ValueExpr::Int(i))
            }
            TokenKind::Float(f) => {
                self.pos += 1;
                Ok(ValueExpr::Float(f))
            }
            TokenKind::Ident(ref s) if s == "true" => {
                self.pos += 1;
                Ok(ValueExpr::Bool(true))
            }
            TokenKind::Ident(ref s) if s == "false" => {
                self.pos += 1;
                Ok(ValueExpr::Bool(false))
            }
            TokenKind::Ident(_) => Ok(ValueExpr::Ident(self.parse_dotted_path()?)),
            TokenKind::LBracket => self.parse_value_list(),
            TokenKind::LBrace => Ok(ValueExpr::Map(self.parse_meta_block()?)),
            _ => Err(self.syntax_err(tok.span, "expected value literal, identifier, list, or block")),
        }
    }

    fn parse_value_list(&mut self) -> Result<ValueExpr> {
        self.expect_kind(&TokenKind::LBracket, "[")?;
        let mut items = Vec::new();
        while self.peek_kind() != &TokenKind::RBracket {
            items.push(self.parse_value()?);
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RBracket, "]")?;
        Ok(ValueExpr::List(items))
    }

    pub(crate) fn parse_meta_block(&mut self) -> Result<BTreeMap<String, ValueExpr>> {
        self.expect_kind(&TokenKind::LBrace, "{")?;
        let mut map = BTreeMap::new();
        while self.peek_kind() != &TokenKind::RBrace {
            let (key, span) = self.expect_ident()?;
            self.expect_kind(&TokenKind::Eq, "=")?;
            let val = self.parse_value()?;
            if map.insert(key.clone(), val).is_some() {
                return Err(self.issue_err("duplicate-field", &key, format!("duplicate meta key '{key}'"), span));
            }
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            }
        }
        self.expect_kind(&TokenKind::RBrace, "}")?;
        Ok(map)
    }

    pub(crate) fn parse_field_type(&mut self) -> Result<FieldType> {
        let (name, span) = self.expect_ident()?;
        match name.as_str() {
            "string" => Ok(FieldType::String),
            "bool" => Ok(FieldType::Bool),
            "int" => Ok(FieldType::Int),
            "float" => Ok(FieldType::Float),
            "path" => Ok(FieldType::Path),
            "list" => self.parse_list_type(span),
            "enum" => self.parse_enum_type(span),
            _ => Err(self.issue_err("invalid-type", &name, format!("unsupported field type '{name}'"), span)),
        }
    }

    fn parse_list_type(&mut self, span: Span) -> Result<FieldType> {
        if self.peek_kind() != &TokenKind::Lt {
            return Ok(FieldType::List);
        }
        self.pos += 1;
        let (inner, inner_span) = self.expect_ident()?;
        self.expect_kind(&TokenKind::Gt, ">")?;
        if inner == "path" {
            Ok(FieldType::ListPath)
        } else {
            Err(self.issue_err(
                "invalid-type",
                format!("list<{inner}>"),
                format!("only list<path> generic list type is supported (got list<{inner}> at {span})"),
                inner_span,
            ))
        }
    }

    fn parse_enum_type(&mut self, span: Span) -> Result<FieldType> {
        self.expect_kind(&TokenKind::LParen, "(")?;
        let mut values = Vec::new();
        while self.peek_kind() != &TokenKind::RParen {
            let (s, _) = self.expect_string()?;
            values.push(s);
            if self.peek_kind() == &TokenKind::Comma {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.expect_kind(&TokenKind::RParen, ")")?;
        if values.is_empty() {
            return Err(self.issue_err("invalid-type", "enum", "enum(...) must list at least one value", span));
        }
        Ok(FieldType::Enum { values })
    }

    pub(crate) fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        while self.peek_kind() == &TokenKind::OrOr {
            self.pos += 1;
            let right = self.parse_and()?;
            left = Expr::Binary { op: BinaryOp::Or, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_cmp()?;
        while self.peek_kind() == &TokenKind::AndAnd {
            self.pos += 1;
            let right = self.parse_cmp()?;
            left = Expr::Binary { op: BinaryOp::And, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn parse_cmp(&mut self) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        while let Some(op) = self.peek_cmp_op() {
            self.pos += 1;
            let right = self.parse_unary()?;
            left = Expr::Binary { op, left: Box::new(left), right: Box::new(right) };
        }
        Ok(left)
    }

    fn peek_cmp_op(&self) -> Option<BinaryOp> {
        match self.peek_kind() {
            TokenKind::EqEq => Some(BinaryOp::Eq),
            TokenKind::Ne => Some(BinaryOp::Ne),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::Ge => Some(BinaryOp::Ge),
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::Le => Some(BinaryOp::Le),
            TokenKind::Ident(s) if s == "in" => Some(BinaryOp::In),
            _ => None,
        }
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        if self.peek_kind() == &TokenKind::Bang {
            self.pos += 1;
            return Ok(Expr::Not(Box::new(self.parse_unary()?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::LParen => {
                self.pos += 1;
                let expr = self.parse_expr()?;
                self.expect_kind(&TokenKind::RParen, ")")?;
                Ok(expr)
            }
            TokenKind::String(s) => {
                self.pos += 1;
                Ok(Expr::Literal(ValueExpr::String(s)))
            }
            TokenKind::Int(i) => {
                self.pos += 1;
                Ok(Expr::Literal(ValueExpr::Int(i)))
            }
            TokenKind::Float(f) => {
                self.pos += 1;
                Ok(Expr::Literal(ValueExpr::Float(f)))
            }
            TokenKind::LBracket => Ok(Expr::Literal(self.parse_value_list()?)),
            TokenKind::Ident(ref s) if s == "true" => {
                self.pos += 1;
                Ok(Expr::Literal(ValueExpr::Bool(true)))
            }
            TokenKind::Ident(ref s) if s == "false" => {
                self.pos += 1;
                Ok(Expr::Literal(ValueExpr::Bool(false)))
            }
            TokenKind::Ident(ref s) if s == "exists" && self.peek_next_kind() == Some(&TokenKind::LParen) => {
                self.pos += 2;
                let path = self.parse_dotted_path()?;
                self.expect_kind(&TokenKind::RParen, ")")?;
                Ok(Expr::Exists(path))
            }
            TokenKind::Ident(_) => Ok(Expr::Path(self.parse_dotted_path()?)),
            _ => Err(self.syntax_err(tok.span, "expected expression")),
        }
    }

    pub(crate) fn parse_edge_target(&mut self) -> Result<EdgeTargetAst> {
        let (first, span) = self.expect_ident()?;
        if first == "block" && self.peek_kind() == &TokenKind::LParen {
            self.pos += 1;
            let (reason, _) = self.expect_string()?;
            self.expect_kind(&TokenKind::RParen, ")")?;
            return Ok(EdgeTargetAst::Block(reason));
        }
        if self.peek_kind() != &TokenKind::Dot {
            return match first.as_str() {
                "exit" => Ok(EdgeTargetAst::Exit),
                "pause" => Ok(EdgeTargetAst::Pause),
                "finish" => Ok(EdgeTargetAst::Finish),
                "block" => Err(self.syntax_err(span, "expected block(\"<reason>\")")),
                _ => Ok(EdgeTargetAst::Ref(first)),
            };
        }
        let mut path = first;
        while self.peek_kind() == &TokenKind::Dot {
            self.pos += 1;
            let (seg, _) = self.expect_ident()?;
            path.push('.');
            path.push_str(&seg);
        }
        Ok(EdgeTargetAst::Ref(path))
    }

    pub(crate) fn parse_optional_cost(&mut self) -> Result<u64> {
        if let TokenKind::Ident(s) = self.peek_kind()
            && s == "cost"
        {
            self.pos += 1;
            let (n, span) = self.expect_u64()?;
            let _ = span;
            return Ok(n);
        }
        Ok(0)
    }

    pub(crate) fn issue_err(
        &self,
        code: &str,
        field: impl Into<String>,
        detail: impl Into<String>,
        span: Span,
    ) -> WfError {
        let f = field.into();
        let d = detail.into();
        WfError::validation(format!("TWL error at {span}: {d}"), vec![Issue::with_span(code, f, d, span)])
    }
}

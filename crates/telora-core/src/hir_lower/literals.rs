use super::*;

impl Lower<'_> {
    pub(super) fn string(&self, node: NodeRef) -> Result<Shape, ()> {
        let text = self
            .cst
            .children(node)
            .find(|child| {
                matches!(
                    self.rule(*child),
                    Some(Rule::StringLiteral | Rule::ConcatExpression)
                )
            })
            .ok_or(())?;
        if self.rule(text) == Some(Rule::StringLiteral) {
            return Ok(Shape::Node(
                HirKind::String(self.plain_string(text)?),
                vec![],
            ));
        }
        let mut parts = vec![];
        if self.is_multiline_literal(text) {
            let mut line_index = 0usize;
            for child in self.cst.children(text) {
                match self.cst.get(child) {
                    Node::Token(Token::LinePrefix, _) => {
                        if line_index > 0 {
                            parts.push(self.synthetic(
                                Role::Part,
                                child,
                                HirKind::String("\n".into()),
                                vec![],
                            ));
                        }
                        line_index += 1;
                    }
                    Node::Rule(Rule::Interpolation, _) => {
                        parts.push(self.interpolation_part(child)?);
                    }
                    Node::Token(
                        Token::StringText
                        | Token::EscChar
                        | Token::EscAscii
                        | Token::EscUnicode
                        | Token::EscWhitespace,
                        _,
                    ) => {
                        parts.push(self.synthetic(
                            Role::Part,
                            child,
                            HirKind::String(self.string_component(child)?),
                            vec![],
                        ));
                    }
                    _ => {}
                }
            }
        } else {
            for component in self.string_components(text) {
                if self.rule(component) == Some(Rule::Interpolation) {
                    parts.push(self.interpolation_part(component)?);
                } else {
                    parts.push(self.synthetic(
                        Role::Part,
                        component,
                        HirKind::String(self.string_component(component)?),
                        vec![],
                    ));
                }
            }
        }
        Ok(Shape::Node(HirKind::InterpolatedString, parts))
    }

    fn interpolation_part(&self, component: NodeRef) -> Result<Input, ()> {
        self.needs_display.set(true);
        let expression = self.first_expression(component)?;
        let receiver = self.synthetic(
            Role::Receiver,
            expression,
            HirKind::Variable("\0interpolation_display".into()),
            vec![],
        );
        let name = self.synthetic(Role::Name, expression, HirKind::Name("fmt".into()), vec![]);
        let callee = self.synthetic(
            Role::Callee,
            expression,
            HirKind::Field,
            vec![receiver, name],
        );
        Ok(self.synthetic(
            Role::Part,
            expression,
            HirKind::Call,
            vec![
                callee,
                Input::expr(Role::Argument, expression),
                self.synthetic(
                    Role::Argument,
                    expression,
                    HirKind::Call,
                    vec![self.synthetic(
                        Role::Callee,
                        expression,
                        HirKind::Variable("\0interpolation_empty".into()),
                        vec![],
                    )],
                ),
            ],
        ))
    }

    pub(super) fn plain_string(&self, node: NodeRef) -> Result<String, ()> {
        let mut text = String::new();
        if self.is_multiline_literal(node) {
            let mut line_index = 0usize;
            for child in self.cst.children(node) {
                match self.cst.get(child) {
                    Node::Token(Token::LinePrefix, _) => {
                        if line_index > 0 {
                            text.push('\n');
                        }
                        line_index += 1;
                    }
                    Node::Token(
                        Token::StringText
                        | Token::EscChar
                        | Token::EscAscii
                        | Token::EscUnicode
                        | Token::EscWhitespace,
                        _,
                    ) => {
                        text.push_str(&self.string_component(child)?);
                    }
                    _ => {}
                }
            }
            return Ok(text);
        }
        for component in self.string_components(node) {
            text.push_str(&self.string_component(component)?);
        }
        Ok(text)
    }

    fn is_multiline_literal(&self, node: NodeRef) -> bool {
        self.cst
            .children(node)
            .find_map(|child| match self.cst.get(child) {
                Node::Token(tok, _) if !tok.is_trivia() => Some(tok),
                _ => None,
            })
            .is_some_and(|tok| {
                matches!(
                    tok,
                    Token::MultiStringStart
                        | Token::MultiRawStringStart
                        | Token::MultiConcatStart
                        | Token::MultiBytesStart
                )
            })
    }

    pub(super) fn is_closed_string(&self, node: NodeRef) -> bool {
        self.cst
            .children(node)
            .last()
            .is_some_and(|child| {
                matches!(
                    self.cst.get(child),
                    Node::Token(
                        Token::StringEnd
                            | Token::RawStringEnd
                            | Token::MultiStringEnd
                            | Token::MultiRawStringEnd,
                        _
                    )
                ) && !self.cst.span(child).is_empty()
            })
    }

    fn string_components(&self, node: NodeRef) -> Vec<NodeRef> {
        let mut output = vec![];
        let mut cursor = node.0;
        let end = match self.cst.get(node) {
            Node::Rule(_, offset) => node.0 + usize::from(offset),
            _ => node.0,
        };
        while cursor <= end {
            let current = NodeRef(cursor);
            match self.cst.get(current) {
                Node::Rule(Rule::Interpolation, offset) => {
                    output.push(current);
                    cursor += usize::from(offset);
                }
                Node::Token(
                    Token::StringText
                    | Token::EscChar
                    | Token::EscAscii
                    | Token::EscUnicode
                    | Token::EscWhitespace,
                    _,
                ) => output.push(current),
                _ => {}
            }
            cursor += 1;
        }
        output
    }

    fn string_component(&self, node: NodeRef) -> Result<String, ()> {
        let text = self.text(node);
        match self.cst.get(node) {
            Node::Token(Token::StringText, _) => Ok(normalize_newlines(&text)),
            Node::Token(Token::EscWhitespace, _) => Ok(String::new()),
            Node::Token(Token::EscChar, _) => {
                let escaped = &text[1..];
                Ok(match escaped {
                    "0" => "\0".into(),
                    "n" => "\n".into(),
                    "r" => "\r".into(),
                    "t" => "\t".into(),
                    "\"" => "\"".into(),
                    "`" => "`".into(),
                    "\\" => "\\".into(),
                    _ => return Err(self.error(node, format!("unsupported escape \\{escaped}"))),
                })
            }
            Node::Token(Token::EscAscii, _) => {
                let digits = text
                    .strip_prefix("\\x")
                    .ok_or_else(|| self.error(node, "invalid ASCII string escape"))?;
                let byte = u8::from_str_radix(digits, 16)
                    .map_err(|_| self.error(node, "invalid ASCII string escape"))?;
                if !byte.is_ascii() {
                    return Err(self.error(node, "\\x string escape must be ASCII"));
                }
                Ok(char::from(byte).to_string())
            }
            Node::Token(Token::EscUnicode, _) => {
                let digits = text
                    .strip_prefix("\\u{")
                    .and_then(|value| value.strip_suffix('}'))
                    .ok_or_else(|| self.error(node, "invalid Unicode scalar escape"))?;
                let scalar = u32::from_str_radix(digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| self.error(node, "invalid Unicode scalar escape"))?;
                Ok(scalar.to_string())
            }
            _ => Err(self.error(node, "expected string text or escape")),
        }
    }

    pub(super) fn bytes(&self, node: NodeRef) -> Result<Shape, ()> {
        let mut saw_start = false;
        let mut line_index = 0usize;
        let mut output = Vec::new();
        for child in self.cst.children(node) {
            match self.cst.get(child) {
                Node::Token(Token::BytesStart | Token::MultiBytesStart, _) => saw_start = true,
                Node::Token(Token::LinePrefix, _) => {
                    if line_index > 0 {
                        output.push(b'\n');
                    }
                    line_index += 1;
                }
                Node::Token(Token::BytesEnd | Token::MultiBytesEnd, _) => {}
                Node::Token(Token::StringText, _) => {
                    output.extend_from_slice(normalize_newlines(&self.text(child)).as_bytes());
                }
                Node::Token(Token::EscChar, _) => {
                    let text = self.text(child);
                    let byte = match &text[1..] {
                        "0" => b'\0',
                        "n" => b'\n',
                        "r" => b'\r',
                        "t" => b'\t',
                        "\"" => b'"',
                        "\\" => b'\\',
                        other => {
                            return Err(self.error(child, format!("unsupported escape \\{other}")));
                        }
                    };
                    output.push(byte);
                }
                Node::Token(Token::EscAscii, _) => {
                    let text = self.text(child);
                    let digits = text
                        .strip_prefix("\\x")
                        .ok_or_else(|| self.error(child, "invalid hex bytes escape"))?;
                    let byte = u8::from_str_radix(digits, 16)
                        .map_err(|_| self.error(child, "invalid hex bytes escape"))?;
                    output.push(byte);
                }
                Node::Token(Token::EscWhitespace | Token::EscUnknown | Token::EscUnterminated, _) => {}
                _ => {}
            }
        }
        if !saw_start {
            return Err(self.error(node, "expected bytes literal"));
        }
        Ok(Shape::Node(HirKind::Bytes(output), vec![]))
    }
}

fn normalize_newlines(text: &str) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_owned()
    }
}

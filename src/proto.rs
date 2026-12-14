use openidea_plugin::{Position, Range};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub message: Vec<String>,
    pub field: Option<Field>,
    pub enum_symbol: Option<EnumSymbol>,
    pub range: Range,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub number: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnumSymbol {
    Type,
    Value(String),
}

impl Symbol {
    pub fn is_type(&self) -> bool {
        self.field.is_none() && !matches!(self.enum_symbol, Some(EnumSymbol::Value(_)))
    }

    pub fn go_enum_constant(&self) -> Option<String> {
        let Some(EnumSymbol::Value(value)) = &self.enum_symbol else {
            return None;
        };
        let prefix = if self.message.len() > 1 {
            &self.message[..self.message.len() - 1]
        } else {
            &self.message
        };
        Some(format!("{}_{value}", prefix.join("_")))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Token<'a> {
    pub(crate) text: &'a str,
    pub(crate) range: Range,
}

pub(crate) fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut input = source.char_indices().peekable();
    let mut at = Position::new(0, 0);
    let mut out = vec![];
    fn advance(at: &mut Position, ch: char) {
        if ch == '\n' {
            at.line += 1;
            at.character = 0;
        } else {
            at.character += ch.len_utf16() as u32;
        }
    }
    while let Some((start, ch)) = input.next() {
        let from = at;
        advance(&mut at, ch);
        if ch.is_whitespace() {
            continue;
        }
        if ch == '/' && input.peek().is_some_and(|(_, c)| matches!(c, '/' | '*')) {
            let (_, kind) = input.next().unwrap();
            advance(&mut at, kind);
            while let Some((_, c)) = input.next() {
                advance(&mut at, c);
                if kind == '/' && c == '\n' {
                    break;
                }
                if kind == '*' && c == '*' && input.peek().is_some_and(|(_, n)| *n == '/') {
                    advance(&mut at, input.next().unwrap().1);
                    break;
                }
            }
            continue;
        }
        if ch == char::from(96) || matches!(ch, '"' | '\'') {
            let mut escaped = false;
            for (_, c) in input.by_ref() {
                advance(&mut at, c);
                if c == ch && !escaped {
                    break;
                }
                escaped = c == '\\' && !escaped;
            }
        } else if ch == '_' || ch.is_ascii_alphanumeric() {
            while let Some(&(_, c)) = input.peek() {
                if !(c == '_' || c.is_ascii_alphanumeric()) {
                    break;
                }
                input.next();
                advance(&mut at, c);
            }
        }
        let end = input.peek().map_or(source.len(), |&(i, _)| i);
        out.push(Token {
            text: &source[start..end],
            range: Range::new(from, at),
        });
    }
    out
}

enum Block {
    Message,
    Enum,
    Oneof,
    Other,
}

pub fn symbols(source: &str) -> Vec<Symbol> {
    let input = tokens(source);
    let mut messages = Vec::<String>::new();
    let mut blocks = vec![];
    let mut symbols = vec![];
    let mut start = 0;
    let mut brackets = 0u32;
    for (index, token) in input.iter().enumerate() {
        match token.text {
            "[" => brackets += 1,
            "]" => brackets = brackets.saturating_sub(1),
            "{" if brackets == 0 => {
                let head = &input[start..index];
                let block = match head {
                    [kind, name] if matches!(kind.text, "message" | "enum") => {
                        messages.push(name.text.to_owned());
                        symbols.push(Symbol {
                            message: messages.clone(),
                            field: None,
                            enum_symbol: (kind.text == "enum").then_some(EnumSymbol::Type),
                            range: name.range,
                        });
                        if kind.text == "enum" {
                            Block::Enum
                        } else {
                            Block::Message
                        }
                    }
                    [kind, _]
                        if kind.text == "oneof"
                            && matches!(blocks.last(), Some(Block::Message)) =>
                    {
                        Block::Oneof
                    }
                    _ => Block::Other,
                };
                blocks.push(block);
                start = index + 1;
            }
            "}" if brackets == 0 => {
                if matches!(blocks.pop(), Some(Block::Message | Block::Enum)) {
                    messages.pop();
                }
                start = index + 1;
            }
            "=" if brackets == 0 && matches!(blocks.last(), Some(Block::Enum)) => {
                if let [name] = &input[start..index] {
                    symbols.push(Symbol {
                        message: messages.clone(),
                        field: None,
                        enum_symbol: Some(EnumSymbol::Value(name.text.to_owned())),
                        range: name.range,
                    });
                }
            }
            "=" if brackets == 0
                && matches!(blocks.last(), Some(Block::Message | Block::Oneof)) =>
            {
                let head = &input[start..index];
                let Some(name) = head.last().filter(|_| head.len() >= 2) else {
                    continue;
                };
                if matches!(head[0].text, "option" | "reserved" | "extensions") {
                    continue;
                }
                let Some(number) = input
                    .get(index + 1)
                    .and_then(|number| number.text.parse::<u32>().ok())
                else {
                    continue;
                };
                symbols.push(Symbol {
                    message: messages.clone(),
                    field: Some(Field {
                        name: name.text.to_owned(),
                        number,
                    }),
                    enum_symbol: None,
                    range: name.range,
                });
            }
            ";" if brackets == 0 => start = index + 1,
            _ => {}
        }
    }
    symbols
}

pub fn at(symbols: &[Symbol], point: Position) -> Option<usize> {
    symbols
        .iter()
        .position(|symbol| symbol.range.start <= point && point < symbol.range.end)
}

pub(crate) fn go_package<'a>(input: &[Token<'a>]) -> Option<&'a str> {
    input.windows(4).find_map(|part| {
        if part[0].text != "option" || part[1].text != "go_package" || part[2].text != "=" {
            return None;
        }
        let value = part[3].text.trim_matches(['"', char::from(39)]);
        Some(value.split_once(';').map_or(value, |(path, _)| path))
    })
}

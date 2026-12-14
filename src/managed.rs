use std::collections::BTreeMap;

use openidea_plugin::Position;

use crate::proto::{self, EnumSymbol, Symbol, Token};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Java,
    CSharp,
}

impl Language {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Java => "java",
            Self::CSharp => "cs",
        }
    }

    pub fn key(self, owner: &str, field: Option<u32>) -> String {
        let suffix = field.map_or_else(String::new, |number| format!("#{number}"));
        format!("proto-usages/{}/{owner}{suffix}", self.extension())
    }

    pub fn enum_key(self, owner: &str, value: &str) -> String {
        format!("{}#enum:{value}", self.key(owner, None))
    }

    pub fn enum_members(self, owner: &str, original: &str) -> Vec<String> {
        match self {
            Self::Java => vec![original.to_owned(), format!("{original}_VALUE")],
            Self::CSharp => vec![csharp_enum_name(
                owner.rsplit('.').next().unwrap_or(owner),
                original,
            )],
        }
    }

    fn field_members(self, proto_name: &str) -> Vec<String> {
        let name = pascal(proto_name);
        match self {
            Self::Java => [
                "get|",
                "set|",
                "has|",
                "clear|",
                "merge|",
                "add|",
                "addAll|",
                "remove|",
                "get|Bytes",
                "set|Bytes",
                "get|List",
                "get|Count",
                "get|Builder",
                "get|BuilderList",
                "get|OrBuilder",
                "get|OrBuilderList",
                "get|Value",
                "get|ValueList",
                "set|Value",
                "add|Value",
                "addAll|Value",
                "get|Map",
                "get|OrDefault",
                "get|OrThrow",
                "contains|",
                "put|",
                "putAll|",
                "getMutable|",
                "get|ValueMap",
                "get|ValueOrDefault",
                "get|ValueOrThrow",
                "put|Value",
                "putAll|Value",
            ]
            .iter()
            .map(|pattern| pattern.replace('|', &name))
            .collect(),
            Self::CSharp => vec![name.clone(), format!("Has{name}"), format!("Clear{name}")],
        }
    }

    fn field_constant(self, token: &str) -> bool {
        match self {
            Self::Java => token.ends_with("_FIELD_NUMBER"),
            Self::CSharp => token.ends_with("FieldNumber"),
        }
    }
}

pub const LANGUAGES: [Language; 2] = [Language::Java, Language::CSharp];

pub struct Schema {
    pub language: Language,
    pub namespace: String,
    wrapper: String,
    multiple: bool,
}

impl Schema {
    pub fn new(language: Language, stem: &str, source: &str, symbols: &[Symbol]) -> Self {
        let input = proto::tokens(source);
        let fallback = proto_package(&input);
        let (namespace, mut wrapper, multiple) = match language {
            Language::Java => (
                option(&input, "java_package")
                    .unwrap_or(&fallback)
                    .to_owned(),
                option(&input, "java_outer_classname")
                    .map(str::to_owned)
                    .unwrap_or_else(|| pascal(stem)),
                option(&input, "java_multiple_files") == Some("true"),
            ),
            Language::CSharp => (
                option(&input, "csharp_namespace")
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        fallback
                            .split('.')
                            .map(pascal)
                            .collect::<Vec<_>>()
                            .join(".")
                    }),
                pascal(stem),
                false,
            ),
        };
        if language == Language::Java
            && option(&input, "java_outer_classname").is_none()
            && (symbols
                .iter()
                .any(|symbol| symbol.message.contains(&wrapper))
                || input.windows(2).any(|pair| {
                    matches!(pair[0].text, "service" | "enum") && pair[1].text == wrapper
                }))
        {
            wrapper.push_str("OuterClass");
        }
        Self {
            language,
            namespace,
            wrapper,
            multiple,
        }
    }

    pub fn owner(&self, message: &[String]) -> String {
        let name = match self.language {
            Language::Java if !self.multiple => format!("{}.{}", self.wrapper, message.join(".")),
            Language::Java => message.join("."),
            Language::CSharp => message.join(".Types."),
        };
        qualified(&self.namespace, &name)
    }

    pub fn files(&self, symbols: &[Symbol]) -> Vec<String> {
        let mut names = vec![self.wrapper.clone()];
        if self.language == Language::Java && self.multiple {
            for symbol in symbols
                .iter()
                .filter(|symbol| symbol.message.len() == 1 && symbol.is_type())
            {
                names.push(symbol.message[0].clone());
                if symbol.enum_symbol.is_none() {
                    names.push(format!("{}OrBuilder", symbol.message[0]));
                }
            }
        }
        names.sort();
        names.dedup();
        let ext = self.language.extension();
        names
            .into_iter()
            .map(|name| format!("**/{name}.{ext}"))
            .collect()
    }

    pub fn field_names(&self, field: &str) -> Vec<String> {
        self.language.field_members(field)
    }
}

pub fn generated_source(text: &str) -> Option<&str> {
    let mut header = text.lines().take(16);
    let generated = header
        .clone()
        .any(|line| line.contains("Generated by the protocol buffer compiler"));
    if !generated {
        return None;
    }
    header.find_map(|line| {
        line.trim_start()
            .strip_prefix("//")?
            .trim_start()
            .strip_prefix("source: ")
            .map(str::trim)
    })
}

pub fn declarations(schema: &Schema, source: &str, symbols: &[Symbol]) -> Vec<Vec<Position>> {
    let tokens = proto::tokens(source);
    let mut frames = Vec::<Option<String>>::new();
    let mut classes = BTreeMap::<String, Members>::new();
    let mut start = 0;
    for (i, token) in tokens.iter().enumerate() {
        let parent = frames.last().and_then(Option::as_deref);
        let header = &tokens[start..i];
        if let Some(record) = parent
            .and_then(|owner| classes.get_mut(owner))
            .filter(|class| class.is_enum)
        {
            record_enum(schema.language, &tokens, i, record);
        }
        match token.text {
            "{" => {
                let class = class_name(header).map(|(kind, name)| {
                    let path = qualified(parent.unwrap_or(&schema.namespace), name.text);
                    let members = classes.entry(path.clone()).or_default();
                    members.position = Some(name.range.start);
                    members.is_enum = kind == "enum";
                    path
                });
                if class.is_none() {
                    if let Some(parent) = parent {
                        record_member(schema.language, &mut classes, parent, header, false);
                    }
                }
                let namespace = header
                    .first()
                    .filter(|token| token.text == "namespace")
                    .map(|_| {
                        header[1..]
                            .iter()
                            .map(|token| token.text)
                            .collect::<String>()
                    });
                frames.push(class.or(namespace));
                start = i + 1;
            }
            ";" => {
                if let Some(parent) = parent {
                    record_member(schema.language, &mut classes, parent, header, true);
                }
                start = i + 1;
            }
            "}" => {
                frames.pop();
                start = i + 1;
            }
            _ => {}
        }
    }

    symbols
        .iter()
        .map(|symbol| {
            let owner = schema.owner(&symbol.message);
            let main = classes.get(&owner);
            if let Some(EnumSymbol::Value(value)) = &symbol.enum_symbol {
                let Some(main) = main else { return vec![] };
                if schema.language == Language::CSharp {
                    return main.enum_values.get(value).copied().into_iter().collect();
                }
                return schema
                    .language
                    .enum_members(&owner, value)
                    .iter()
                    .filter_map(|name| main.enum_values.get(name).copied())
                    .collect();
            }
            let Some(field) = &symbol.field else {
                return main
                    .and_then(|record| record.position)
                    .into_iter()
                    .collect();
            };
            let names = schema.field_names(&field.name);
            let mut positions = Vec::new();
            let mut related = vec![owner.clone()];
            if schema.language == Language::Java {
                related.extend([format!("{owner}.Builder"), format!("{owner}OrBuilder")]);
            }
            // An OrBuilder file has no field constants. Its full class name still
            // identifies the message and its accessor names come from the schema.
            for class in related.iter().filter_map(|name| classes.get(name)) {
                positions.extend(
                    class
                        .methods
                        .iter()
                        .filter_map(|(name, position)| names.contains(name).then_some(*position)),
                );
            }
            if let Some(position) = main.and_then(|class| class.constants.get(&field.number)) {
                positions.push(*position);
            }
            positions.sort();
            positions.dedup();
            positions
        })
        .collect()
}

#[derive(Default)]
struct Members {
    position: Option<Position>,
    is_enum: bool,
    enum_values: BTreeMap<String, Position>,
    methods: Vec<(String, Position)>,
    constants: BTreeMap<u32, Position>,
}

fn record_member(
    language: Language,
    classes: &mut BTreeMap<String, Members>,
    owner: &str,
    header: &[Token<'_>],
    semicolon: bool,
) {
    let header = if language == Language::CSharp {
        let start = header
            .iter()
            .rposition(|token| token.text == "]")
            .filter(|_| header.first().is_some_and(|token| token.text == "["))
            .map_or(0, |i| i + 1);
        &header[start..]
    } else {
        header
    };
    if semicolon {
        if let Some((name, value)) = header.windows(3).find_map(|pair| {
            (pair[1].text == "=" && language.field_constant(pair[0].text))
                .then(|| Some((pair[0], pair[2].text.parse::<u32>().ok()?)))
                .flatten()
        }) {
            classes
                .entry(owner.to_owned())
                .or_default()
                .constants
                .insert(value, name.range.start);
            return;
        }
    }
    if header.iter().any(|item| item.text == "=") {
        return;
    }
    let member = header
        .iter()
        .position(|item| item.text == "(")
        .and_then(|i| i.checked_sub(1).and_then(|i| header.get(i)))
        .or_else(|| {
            (language == Language::CSharp && !semicolon)
                .then(|| header.last())
                .flatten()
        });
    if let Some(member) =
        member.filter(|token| token.text.starts_with(|c: char| c.is_ascii_alphabetic()))
    {
        classes
            .entry(owner.to_owned())
            .or_default()
            .methods
            .push((member.text.to_owned(), member.range.start));
    }
}

fn record_enum(language: Language, input: &[Token<'_>], i: usize, record: &mut Members) {
    let item = input[i];
    match language {
        Language::Java => {
            let next = input.get(i + 1).map(|token| token.text);
            if item
                .text
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && (next == Some("=") && input.get(i + 2).is_some_and(|token| token.text != "=")
                    || next == Some("("))
            {
                record
                    .enum_values
                    .entry(item.text.to_owned())
                    .or_insert(item.range.start);
            }
        }
        Language::CSharp if item.text == "OriginalName" => {
            let rest = &input[i + 1..];
            let [open, original, ..] = rest else { return };
            if open.text == "("
                && let Some(end) = rest.iter().take(24).position(|token| token.text == "]")
                && let Some(value) = rest.get(end + 1)
                && rest.get(end + 2).is_some_and(|token| token.text == "=")
            {
                record.enum_values.insert(
                    original.text.trim_matches('"').to_owned(),
                    value.range.start,
                );
            }
        }
        Language::CSharp => {}
    }
}

fn class_name<'a>(header: &[Token<'a>]) -> Option<(&'a str, Token<'a>)> {
    header.windows(2).find_map(|pair| {
        (matches!(pair[0].text, "class" | "interface" | "enum")
            && pair[1].text.starts_with(|c: char| c.is_ascii_alphabetic()))
        .then_some((pair[0].text, pair[1]))
    })
}

fn option<'a>(input: &[Token<'a>], name: &str) -> Option<&'a str> {
    input.windows(4).find_map(|p| {
        (p[0].text == "option" && p[1].text == name && p[2].text == "=")
            .then(|| p[3].text.trim_matches(['"', char::from(39)]))
    })
}

fn proto_package(input: &[Token<'_>]) -> String {
    let Some(at) = input.iter().position(|token| token.text == "package") else {
        return String::new();
    };
    input[at + 1..]
        .iter()
        .take_while(|token| token.text != ";")
        .map(|token| token.text)
        .collect()
}

pub fn qualified(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        suffix.to_owned()
    } else {
        format!("{prefix}.{suffix}")
    }
}

fn pascal(value: &str) -> String {
    let mut capitalize = true;
    let mut name = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(if capitalize {
                ch.to_ascii_uppercase()
            } else {
                ch
            });
            capitalize = ch.is_ascii_digit();
        } else {
            capitalize = true;
        }
    }
    name
}

// protoc drops a matching enum prefix (case and underscore insensitive),
// then uses word boundaries and case transitions to name the C# member.
fn csharp_enum_name(owner: &str, value: &str) -> String {
    let mut pieces = value.char_indices().filter(|(_, ch)| *ch != '_');
    let matched = owner.bytes().filter(|ch| *ch != b'_').all(|ch| {
        pieces
            .next()
            .is_some_and(|(_, part)| (ch as char).eq_ignore_ascii_case(&part))
    });
    let remainder = if matched {
        pieces.next().map_or(value, |(at, _)| &value[at..])
    } else {
        value
    };
    let mut previous = '_';
    let mut name = String::new();
    for ch in remainder.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(if !previous.is_ascii_alphabetic() {
                ch.to_ascii_uppercase()
            } else if previous.is_ascii_uppercase() {
                ch.to_ascii_lowercase()
            } else {
                ch
            });
        }
        previous = ch;
    }
    if name.starts_with(|ch: char| ch.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

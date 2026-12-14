use std::collections::{BTreeMap, BTreeSet};

use openidea_plugin::{host::Project, indexing::Anchor};

use crate::{
    managed::{self, Language, Schema},
    proto::{self, EnumSymbol, Token},
};

type Messages = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Default)]
pub struct Catalog {
    projects: BTreeMap<(String, &'static str), (u64, Messages)>,
}

impl Catalog {
    pub fn references(&mut self, project: &Project, language: Language, text: &str) -> Vec<Anchor> {
        let root = project.root().unwrap_or_default();
        let generation = project.generation().unwrap_or_default();
        let (cached_generation, messages) = self
            .projects
            .entry((root, language.extension()))
            .or_insert_with(|| (generation, collect(project, language)));
        if *cached_generation != generation {
            *messages = collect(project, language);
            *cached_generation = generation;
        }
        references(language, text, messages)
    }
}

fn collect(project: &Project, language: Language) -> Messages {
    let mut messages = Messages::new();
    for path in project.find_files("**/*.proto", 4096).unwrap_or_default() {
        let (Some(stem), Ok(source)) = (stem(&path), project.read_file(&path)) else {
            continue;
        };
        let symbols = proto::symbols(&source);
        let schema = Schema::new(language, stem, &source, &symbols);
        for symbol in symbols {
            let owner = schema.owner(&symbol.message);
            let members = messages.entry(owner.clone()).or_default();
            if let Some(field) = symbol.field {
                let key = language.key(&owner, Some(field.number));
                for name in schema.field_names(&field.name) {
                    members.insert(name, key.clone());
                }
            }
            if let Some(EnumSymbol::Value(value)) = symbol.enum_symbol {
                let key = language.enum_key(&owner, &value);
                for mut name in language.enum_members(&owner, &value) {
                    if language == Language::CSharp {
                        while members.contains_key(&name) {
                            name.push('_');
                        }
                    }
                    members.insert(name, key.clone());
                }
            }
        }
    }
    messages
}

pub fn stem(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).next()?.strip_suffix(".proto")
}

pub fn definitions(source: &str, path: &str, symbols: &[proto::Symbol]) -> Vec<Anchor> {
    let Some(stem) = stem(path) else {
        return vec![];
    };
    managed::LANGUAGES
        .iter()
        .copied()
        .flat_map(|language| {
            let schema = Schema::new(language, stem, source, symbols);
            symbols.iter().map(move |symbol| Anchor {
                key: match &symbol.enum_symbol {
                    Some(EnumSymbol::Value(value)) => {
                        language.enum_key(&schema.owner(&symbol.message), value)
                    }
                    _ => language.key(
                        &schema.owner(&symbol.message),
                        symbol.field.as_ref().map(|field| field.number),
                    ),
                },
                range: symbol.range,
            })
        })
        .collect()
}

fn references(language: Language, source: &str, messages: &Messages) -> Vec<Anchor> {
    if messages.is_empty() {
        return vec![];
    }
    let input = proto::tokens(source);
    let aliases = Imports::from(language, &input);
    let mut types = BTreeMap::<usize, String>::new();
    for (i, token) in input.iter().enumerate() {
        if !identifier(token.text) || i > 0 && input[i - 1].text == "." {
            continue;
        }
        let mut name = token.text.to_owned();
        let mut end = i;
        let mut found = aliases.resolve(&name, messages).map(|owner| (i, owner));
        while input.get(end + 1).is_some_and(|token| token.text == ".")
            && let Some(next) = input.get(end + 2).filter(|token| identifier(token.text))
        {
            name.push('.');
            name.push_str(next.text);
            end += 2;
            if let Some(owner) = aliases.resolve(&name, messages) {
                found = Some((end, owner));
            }
        }
        if let Some((end, owner)) = found {
            types.insert(end, owner);
        }
    }

    let mut refs = Vec::new();
    let mut variables = BTreeMap::<&str, Option<&str>>::new();
    let mut declarations = BTreeSet::new();
    let mut initializers = BTreeMap::<usize, &str>::new();
    let mut pending_builders = Vec::new();
    for (&end, owner) in &types {
        refs.push(Anchor {
            key: language.key(owner, None),
            range: input[end].range,
        });
        if token(&input, end + 1) == "."
            && let Some(member) = input.get(end + 2)
            && let Some(key) = messages
                .get(owner)
                .and_then(|members| members.get(member.text))
            && key.contains("#enum:")
        {
            refs.push(Anchor {
                key: key.clone(),
                range: member.range,
            });
        }
        let mut next = end + 1;
        // Builder/OrBuilder is a view of this message, not a different schema.
        if token(&input, next) == "." && token(&input, next + 1) == "Builder" {
            next += 2;
        }
        if input.get(next).is_some_and(|name| identifier(name.text))
            && matches!(token(&input, next + 1), "=" | ";" | "," | ")")
        {
            declarations.insert(next);
            bind(&mut variables, input[next].text, owner);
        }
        if token(&input, next) == "."
            && token(&input, next + 1) == "newBuilder"
            && token(&input, next + 2) == "("
        {
            if let Some(after) = closing(&input, next + 2, "(", ")") {
                pending_builders.push((after + 1, owner.as_str()));
            }
            if let Some(var) = assigned_var(&input, end) {
                declarations.insert(var);
                bind(&mut variables, input[var].text, owner);
            }
        }
        if language == Language::CSharp {
            let after = if token(&input, next) == "(" {
                closing(&input, next, "(", ")").map(|i| i + 1)
            } else {
                Some(next)
            };
            if let Some(brace) = after.filter(|&i| token(&input, i) == "{") {
                initializers.insert(brace, owner);
            }
            if let Some(var) = assigned_var(&input, end) {
                declarations.insert(var);
                bind(&mut variables, input[var].text, owner);
            }
        }
    }

    // An unrelated declaration of the same variable name makes lexical
    // type inference unsafe across scopes. Let the language server handle it.
    for (i, item) in input.iter().enumerate().skip(1) {
        if !declarations.contains(&i)
            && identifier(input[i - 1].text)
            && !matches!(input[i - 1].text, "return" | "throw" | "yield" | "new")
            && matches!(token(&input, i + 1), "=" | ";" | "," | ")")
            && let Some(binding) = variables.get_mut(item.text)
        {
            *binding = None;
        }
    }

    let mut frames = vec![];
    for (i, item) in input.iter().enumerate() {
        match item.text {
            "{" | "(" | "[" => frames.push(initializers.get(&i).copied()),
            "}" | ")" | "]" => {
                frames.pop();
            }
            "." if i > 0 && (i < 2 || input[i - 2].text != ".") => {
                if let (Some(Some(owner)), Some(member)) =
                    (variables.get(input[i - 1].text), input.get(i + 1))
                {
                    push_member(&mut refs, messages, owner, *member);
                    if token(&input, i + 2) == "("
                        && let Some(after) = closing(&input, i + 2, "(", ")")
                    {
                        pending_builders.push((after + 1, owner));
                    }
                }
            }
            "=" if i >= 2 && matches!(input[i - 2].text, "{" | ",") => {
                if let Some(Some(owner)) = frames.last() {
                    push_member(&mut refs, messages, owner, input[i - 1]);
                }
            }
            _ => {}
        }
    }

    if language == Language::Java {
        for (mut at, owner) in pending_builders {
            while token(&input, at) == "." && token(&input, at + 2) == "(" {
                let member = input[at + 1];
                // Getters can return a different message. Only keep following builder mutators.
                if !["set", "add", "clear", "merge", "put", "remove"]
                    .iter()
                    .any(|prefix| member.text.starts_with(prefix))
                {
                    break;
                }
                push_member(&mut refs, messages, owner, member);
                let Some(after) = closing(&input, at + 2, "(", ")") else {
                    break;
                };
                at = after + 1;
            }
        }
    }
    refs.sort_by(|a, b| (a.range, &a.key).cmp(&(b.range, &b.key)));
    refs.dedup_by(|a, b| a.range == b.range && a.key == b.key);
    refs
}

fn assigned_var(input: &[Token<'_>], end: usize) -> Option<usize> {
    let mut start = end;
    while start >= 2 && input[start - 1].text == "." && identifier(input[start - 2].text) {
        start -= 2;
    }
    if start > 0 && input[start - 1].text == "new" {
        start -= 1;
    }
    (start >= 3 && input[start - 1].text == "=" && input[start - 3].text == "var")
        .then(|| start - 2)
}

fn bind<'a>(variables: &mut BTreeMap<&'a str, Option<&'a str>>, name: &'a str, owner: &'a str) {
    let entry = variables.entry(name).or_insert(Some(owner));
    if *entry != Some(owner) {
        *entry = None;
    }
}

fn push_member(refs: &mut Vec<Anchor>, messages: &Messages, owner: &str, member: Token<'_>) {
    if let Some(key) = messages
        .get(owner)
        .and_then(|fields| fields.get(member.text))
    {
        refs.push(Anchor {
            key: key.clone(),
            range: member.range,
        });
    }
}

fn identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

fn token<'a>(input: &[Token<'a>], at: usize) -> &'a str {
    input.get(at).map_or("", |token| token.text)
}

fn closing(input: &[Token<'_>], at: usize, left: &str, right: &str) -> Option<usize> {
    let mut depth = 0;
    for (offset, token) in input.get(at..)?.iter().enumerate() {
        if token.text == left {
            depth += 1;
        }
        if token.text == right {
            depth -= 1;
            if depth == 0 {
                return Some(at + offset);
            }
        }
    }
    None
}

#[derive(Default)]
struct Imports {
    aliases: BTreeMap<String, String>,
    namespaces: Vec<String>,
}

impl Imports {
    fn from(language: Language, input: &[Token<'_>]) -> Self {
        let mut imports = Self::default();
        for (i, keyword) in input.iter().enumerate() {
            if !matches!(keyword.text, "import" | "using" | "namespace" | "package") {
                continue;
            }
            let path: Vec<_> = input[i + 1..]
                .iter()
                .take_while(|token| !matches!(token.text, ";" | "{"))
                .map(|token| token.text)
                .collect();
            if path.is_empty()
                || path
                    .iter()
                    .any(|part| !identifier(part) && !matches!(*part, "." | "*" | "="))
            {
                continue;
            }
            if keyword.text == "using" && path.get(1) == Some(&"=") {
                imports
                    .aliases
                    .insert(path[0].to_owned(), path[2..].concat());
            } else if keyword.text == "import"
                && path.last() != Some(&"*")
                && path.first() != Some(&"static")
            {
                imports
                    .aliases
                    .insert(path.last().unwrap().to_string(), path.concat());
            } else if matches!(keyword.text, "namespace" | "package")
                || language == Language::CSharp && keyword.text == "using"
            {
                imports.namespaces.push(path.concat());
            } else if keyword.text == "import" && path.ends_with(&[".", "*"]) {
                imports.namespaces.push(path[..path.len() - 2].concat());
            }
        }
        imports
    }

    fn resolve(&self, raw: &str, messages: &Messages) -> Option<String> {
        let name = raw.strip_suffix("OrBuilder").unwrap_or(raw);
        if messages.contains_key(name) {
            return Some(name.to_owned());
        }
        let (head, tail) = raw.split_once('.').unwrap_or((raw, ""));
        if let Some(alias) = self.aliases.get(head) {
            let expanded = if tail.is_empty() {
                alias.clone()
            } else {
                managed::qualified(alias, tail)
            };
            let expanded = expanded.strip_suffix("OrBuilder").unwrap_or(&expanded);
            if messages.contains_key(expanded) {
                return Some(expanded.to_owned());
            }
        }
        let mut candidates: Vec<_> = self
            .namespaces
            .iter()
            .map(|prefix| managed::qualified(prefix, name))
            .filter(|candidate| messages.contains_key(candidate))
            .collect();
        candidates.sort();
        candidates.dedup();
        (candidates.len() == 1).then(|| candidates.remove(0))
    }
}

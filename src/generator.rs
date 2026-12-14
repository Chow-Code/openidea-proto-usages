use std::collections::BTreeMap;

use openidea_plugin::{Position, host::Project};

use crate::{managed, proto::Symbol};

pub trait Generator: Sync {
    fn output_glob(&self, proto_stem: &str) -> String;
    fn accepts(&self, proto_path: &str, generated: &str) -> bool;
    fn declarations(&self, generated: &str, symbols: &[Symbol]) -> Vec<Vec<Position>>;
    fn is_generated(&self, path: &str) -> bool;
}

pub static GENERATORS: &[&dyn Generator] = &[&Go];

pub struct Target {
    pub path: String,
    pub declarations: Vec<Position>,
}

pub fn targets(
    project: &Project,
    proto_path: &str,
    source: &str,
    symbols: &[Symbol],
) -> Vec<Vec<Target>> {
    let path = proto_path.replace('\\', "/");
    let stem = path
        .rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(".proto"))
        .unwrap_or_default();
    let mut targets: Vec<Vec<Target>> = (0..symbols.len()).map(|_| vec![]).collect();
    if stem.is_empty() {
        return targets;
    }
    for generator in GENERATORS {
        for path in project
            .find_files(&generator.output_glob(stem), 128)
            .unwrap_or_default()
        {
            let Ok(text) = project.read_file(&path) else {
                continue;
            };
            if !generator.accepts(&proto_path.replace('\\', "/"), &text) {
                continue;
            }
            for (target, declarations) in targets
                .iter_mut()
                .zip(generator.declarations(&text, symbols))
            {
                if !declarations.is_empty() {
                    target.push(Target {
                        path: path.clone(),
                        declarations,
                    });
                }
            }
        }
    }
    for language in managed::LANGUAGES {
        let schema = managed::Schema::new(language, stem, source, symbols);
        for pattern in schema.files(symbols) {
            for generated_path in project.find_files(&pattern, 128).unwrap_or_default() {
                let Ok(text) = project.read_file(&generated_path) else {
                    continue;
                };
                if !managed::generated_source(&text)
                    .is_some_and(|source| matches_source(&path, source))
                {
                    continue;
                }
                for (target, declarations) in targets
                    .iter_mut()
                    .zip(managed::declarations(&schema, &text, symbols))
                {
                    if !declarations.is_empty() {
                        target.push(Target {
                            path: generated_path.clone(),
                            declarations,
                        });
                    }
                }
            }
        }
    }

    targets
}

struct Go;

impl Generator for Go {
    fn output_glob(&self, proto_stem: &str) -> String {
        format!("**/{proto_stem}.pb.go")
    }

    fn accepts(&self, proto_path: &str, generated: &str) -> bool {
        generated
            .lines()
            .take(16)
            .find_map(|line| line.strip_prefix("// source: "))
            .is_some_and(|source| matches_source(proto_path, source.trim()))
    }

    fn declarations(&self, generated: &str, symbols: &[Symbol]) -> Vec<Vec<Position>> {
        let mut types = BTreeMap::<&str, Position>::new();
        let mut fields = BTreeMap::<(&str, u32, &str), (&str, Position)>::new();
        let mut constants = BTreeMap::new();
        let mut getters = BTreeMap::<(&str, &str), Position>::new();
        let mut contains = None;
        for (index, line) in generated.lines().enumerate() {
            let index = index as u32;
            if let Some(name) = line
                .strip_prefix("type ")
                .and_then(|tail| tail.strip_suffix(" struct {"))
            {
                types.insert(name, pos(line, index, 5));
                contains = Some(name);
            } else if let Some(name) = line
                .strip_prefix("type ")
                .and_then(|tail| tail.strip_suffix(" int32"))
            {
                types.insert(name, pos(line, index, 5));
            } else if line == "}" {
                contains = None;
            } else if let Some(owner) = contains {
                if let Some((field, number, name)) = go_field(line) {
                    let offset = line.len() - line.trim_start().len();
                    fields.insert((owner, number, name), (field, pos(line, index, offset)));
                }
            } else if let Some((owner, getter, offset)) = accessor(line) {
                getters.insert((owner, getter), pos(line, index, offset));
            } else if let Some((declaration, _)) = line.split_once('=') {
                let parts: Vec<_> = declaration.split_whitespace().collect();
                if let [constant, owner] = parts.as_slice() {
                    constants.insert(
                        (*owner, *constant),
                        pos(line, index, line.len() - line.trim_start().len()),
                    );
                }
            }
        }
        symbols
            .iter()
            .map(|symbol| {
                let owner = symbol.message.join("_");
                if let Some(name) = symbol.go_enum_constant() {
                    return constants
                        .get(&(owner.as_str(), name.as_str()))
                        .copied()
                        .into_iter()
                        .collect();
                }
                let Some(field) = &symbol.field else {
                    return types.get(owner.as_str()).copied().into_iter().collect();
                };
                let declaration = fields
                    .get(&(owner.as_str(), field.number, field.name.as_str()))
                    .or_else(|| {
                        fields.iter().find_map(|(&(wrapper, number, name), entry)| {
                            let suffix = wrapper.strip_prefix(&owner)?.strip_prefix('_')?;
                            (number == field.number && name == field.name && suffix == entry.0)
                                .then_some(entry)
                        })
                    });
                let mut matches = vec![];
                if let Some(&(name, position)) = declaration {
                    matches.push(position);
                    for prefix in ["Get", "Set", "Has", "Clear"] {
                        let method = format!("{prefix}{name}");
                        matches.extend(getters.get(&(owner.as_str(), method.as_str())));
                    }
                }
                matches
            })
            .collect()
    }

    fn is_generated(&self, path: &str) -> bool {
        path.ends_with(".pb.go")
    }
}

fn pos(line: &str, index: u32, offset: usize) -> Position {
    Position::new(index, line[..offset].encode_utf16().count() as u32)
}

pub(crate) fn go_field(line: &str) -> Option<(&str, u32, &str)> {
    let field = line.split_whitespace().next()?;
    let tag = line.split_once("protobuf:\"")?.1.split_once('"')?.0;
    let mut segments = tag.split(',');
    segments.next()?;
    let number = segments.next()?.parse().ok()?;
    let original = segments.find_map(|part| part.strip_prefix("name="))?;
    Some((field, number, original))
}

fn accessor(line: &str) -> Option<(&str, &str, usize)> {
    let (receiver, signature) = line.strip_prefix("func (")?.split_once(") ")?;
    let owner = receiver.split_whitespace().nth(1)?.trim_start_matches('*');
    let name = signature.split_once('(')?.0;
    let offset = line.len() - signature.len();
    Some((owner, name, offset))
}

fn matches_source(path: &str, source: &str) -> bool {
    let source = source.replace('\\', "/");
    path == source
        || path
            .strip_suffix(&source)
            .is_some_and(|prefix| prefix.ends_with('/'))
}

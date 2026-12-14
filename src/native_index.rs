use std::collections::BTreeMap;

use openidea_plugin::{
    host::{self, Project},
    indexing::{Anchor, Document, Edges},
};

use crate::{
    generator::go_field,
    proto::{self, Token},
};

#[derive(Default)]
pub struct NativeIndex {
    aliases: BTreeMap<(String, String), Option<String>>,
    fields: BTreeMap<(String, String), GoFields>,
    managed: crate::managed_index::Catalog,
}

impl NativeIndex {
    pub fn index(&mut self, doc: &Document) -> Edges {
        if doc.path.ends_with(".proto") {
            let input = proto::tokens(&doc.text);
            let symbols = proto::symbols(&doc.text);
            let mut definitions = crate::managed_index::definitions(&doc.text, &doc.path, &symbols);
            if let Some(package) = proto::go_package(&input) {
                definitions.extend(symbols.into_iter().map(|symbol| {
                    let name = symbol.message.join("_");
                    let key = match symbol.field {
                        Some(field) => field_key(package, &name, field.number),
                        None => message_key(package, &symbol.go_enum_constant().unwrap_or(name)),
                    };
                    Anchor {
                        key,
                        range: symbol.range,
                    }
                }));
            }
            return Edges {
                definitions,
                ..Edges::default()
            };
        }
        if let Some(language) = crate::managed::LANGUAGES.iter().copied().find(|language| {
            doc.path
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension == language.extension())
        }) {
            let references = if crate::managed::generated_source(&doc.text).is_none()
                && let Some(project) = host::project_of(&doc.path)
            {
                self.managed.references(&project, language, &doc.text)
            } else {
                vec![]
            };
            return Edges {
                references,
                ..Edges::default()
            };
        }

        if !doc.path.ends_with(".go")
            || doc.path.ends_with(".pb.go")
            || !doc.text.contains("import")
        {
            return Edges::default();
        }
        let Some(project) = host::project_of(&doc.path) else {
            return Edges::default();
        };
        let input = proto::tokens(&doc.text);
        let root = project.root().unwrap_or_default();
        let imports = go_imports(&input, |path| {
            self.aliases
                .entry((root.clone(), path.to_owned()))
                .or_insert_with(|| default_package(&project, path))
                .clone()
        });
        let mut references: Vec<_> = input
            .windows(3)
            .filter_map(|triple| {
                let package = imports.get(triple[0].text)?;
                let member = triple[2];
                (triple[1].text == "." && member.text.starts_with(|c: char| c.is_ascii_uppercase()))
                    .then(|| Anchor {
                        key: message_key(package, member.text),
                        range: member.range,
                    })
            })
            .collect();
        references.extend(composite_fields(
            &input,
            &imports,
            |package, message, field| {
                self.fields
                    .entry((root.clone(), package.to_owned()))
                    .or_insert_with(|| read_go_fields(&project, package))
                    .get(message)?
                    .get(field)
                    .copied()
            },
        ));
        Edges {
            references,
            ..Edges::default()
        }
    }
}

type GoFields = BTreeMap<String, BTreeMap<String, u32>>;

fn field_key(package: &str, message: &str, number: u32) -> String {
    format!("{}.{number}", message_key(package, message))
}

/// Only keyed entries directly inside an explicitly typed composite literal are
/// attributed here. Nested closures and untyped nested literals do not inherit
/// the surrounding message's field names.
fn composite_fields(
    input: &[Token<'_>],
    imports: &BTreeMap<String, &str>,
    mut number: impl FnMut(&str, &str, &str) -> Option<u32>,
) -> Vec<Anchor> {
    let mut blocks = vec![];
    let mut references = vec![];
    for (index, token) in input.iter().enumerate() {
        match token.text {
            "{" => {
                let owner = index.checked_sub(3).and_then(|from| {
                    let [qualifier, dot, message] = &input[from..index] else {
                        return None;
                    };
                    (dot.text == ".").then_some((*imports.get(qualifier.text)?, message.text))
                });
                blocks.push(owner);
            }
            "(" | "[" => blocks.push(None),
            "}" | ")" | "]" => {
                blocks.pop();
            }
            ":" if index >= 2 && matches!(input[index - 2].text, "{" | ",") => {
                let Some(&(package, message)) = blocks.last().and_then(Option::as_ref) else {
                    continue;
                };
                let field = input[index - 1];
                if let Some(number) = number(package, message, field.text) {
                    references.push(Anchor {
                        key: field_key(package, message, number),
                        range: field.range,
                    });
                }
            }
            _ => {}
        }
    }
    references
}

fn read_go_fields(project: &Project, import: &str) -> GoFields {
    let Some(directory) = relative_package(project, import) else {
        return GoFields::new();
    };
    let mut files = project
        .find_files(&format!("{directory}/*.pb.go"), 128)
        .unwrap_or_default();
    if let Some(base) = directory.rsplit('/').next() {
        files.push(format!("{directory}/{base}.pb.go"));
    }
    let mut fields = GoFields::new();
    for file in files {
        let Ok(generated) = project.read_file(&file) else {
            continue;
        };
        if !generated
            .lines()
            .take(16)
            .any(|line| line.starts_with("// source: ") && line.ends_with(".proto"))
        {
            continue;
        }
        let mut owner = None;
        for line in generated.lines() {
            if let Some(name) = line
                .strip_prefix("type ")
                .and_then(|tail| tail.strip_suffix(" struct {"))
            {
                owner = Some(name);
            } else if line == "}" {
                owner = None;
            } else if let (Some(owner), Some((field, number, _))) = (owner, go_field(line)) {
                fields
                    .entry(owner.to_owned())
                    .or_default()
                    .insert(field.to_owned(), number);
            }
        }
    }
    fields
}

fn relative_package(project: &Project, import: &str) -> Option<String> {
    let module = project.read_file("go.mod").ok()?;
    let module = module
        .lines()
        .find_map(|line| line.trim().strip_prefix("module "))?
        .trim_matches('"');
    Some(import.strip_prefix(module)?.strip_prefix('/')?.to_owned())
}

fn message_key(package: &str, name: &str) -> String {
    format!("proto-usages/go/{package}#{name}")
}

fn go_imports<'a>(
    input: &[Token<'a>],
    mut default: impl FnMut(&str) -> Option<String>,
) -> BTreeMap<String, &'a str> {
    let mut packages = BTreeMap::new();
    let mut input = input.iter().peekable();
    while let Some(item) = input.next() {
        if item.text != "import" {
            continue;
        }
        let grouped = input.next_if(|token| token.text == "(").is_some();
        while let Some(item) = input.next() {
            if item.text == ")" {
                break;
            }
            let (alias, package) = if let Some(path) = literal(item.text) {
                (default(path), path)
            } else if let Some(path) = input.next().and_then(|token| literal(token.text)) {
                (Some(item.text.to_owned()), path)
            } else {
                break;
            };
            if let Some(alias) = alias.filter(|alias| !matches!(alias.as_str(), "." | "_")) {
                packages.insert(alias, package);
            }
            if !grouped {
                break;
            }
        }
    }
    packages
}

fn literal(text: &str) -> Option<&str> {
    for quote in ['"', char::from(96)] {
        if let Some(value) = text
            .strip_prefix(quote)
            .and_then(|text| text.strip_suffix(quote))
        {
            return Some(value);
        }
    }
    None
}

fn default_package(project: &Project, import: &str) -> Option<String> {
    let basename = import.rsplit('/').next()?;
    let suffix = relative_package(project, import)?;
    let file = format!("{suffix}/{basename}.pb.go");
    let generated = project
        .read_file(&file)
        .or_else(|_| {
            let first = project
                .find_files(&format!("{suffix}/*.pb.go"), 1)?
                .into_iter()
                .next()
                .ok_or_else(|| openidea_plugin::Error::NotFound(file))?;
            project.read_file(&first)
        })
        .ok()?;
    generated
        .lines()
        .take(16)
        .find_map(|line| line.strip_prefix("package ").map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn links_proto_message_through_generated_package_name() {
        let mock = MockHost::install().with_capabilities(&["project.read"]);
        mock.set_project_root(Some("/game"));
        mock.add_file("go.mod", "module example_test\n");
        mock.add_file(
            "proto/cmsg/code/event_feed/event_feed.pb.go",
            "// source: cmsg/define/event_feed.proto\npackage eventfeedpb\n",
        );
        let schema = Document {
            path: "/game/proto/cmsg/define/event_feed.proto".into(),
            text: "option go_package = \"example_test/proto/cmsg/code/event_feed;eventfeedpb\";\nmessage UpdateEventRequest {}".into(),
            symbols: vec![],
        };
        let go = Document {
            path: "/game/svr/game/handler/cluster/event_feed_handler.go".into(),
            text: "package cluster\nimport (\n \"example_test/proto/cmsg/code/event_feed\"\n other \"example.com/other\"\n)\nfunc handle(req *eventfeedpb.UpdateEventRequest) {}\nvar _ = other.UpdateEventRequest{}".into(),
            symbols: vec![],
        };
        let mut index = NativeIndex::default();
        let key = &index
            .index(&schema)
            .definitions
            .into_iter()
            .find(|anchor| anchor.key.starts_with("proto-usages/go/"))
            .unwrap()
            .key;
        let out = index.index(&go);
        assert_eq!(
            out.references
                .iter()
                .filter(|reference| &reference.key == key)
                .count(),
            1
        );
    }

    #[test]
    fn battle_pass_time_links_to_its_proto_field() {
        let mock = MockHost::install().with_capabilities(&["project.read"]);
        mock.set_project_root(Some("/game"));
        mock.add_file("go.mod", "module example_test\n");
        mock.add_file(
            "proto/cmsg/code/battle/battle.pb.go",
            concat!(
                "// source: cmsg/define/battle.proto\n",
                "package battlepb\n",
                "type RoundMetrics struct {\n",
                "\\tPassTime int64 ",
                "`protobuf:\"varint,1,opt,name=PassTime,proto3\"`\n",
                "}\n",
            )
            .replace("\\t", "\t")
            .as_str(),
        );
        let schema = Document {
            path: "/game/proto/cmsg/define/battle.proto".into(),
            text: concat!(
                "option go_package = \"example_test/proto/cmsg/code/battle;battlepb\";\n",
                "message RoundMetrics {\n",
                "  int64 PassTime = 1;\n",
                "}\n",
                "message Other { int64 PassTime = 1; }\n",
            )
            .into(),
            symbols: vec![],
        };
        let go = Document {
            path: "/game/svr/game/application/service/speed_clear_test.go".into(),
            text: concat!(
                "package service\n",
                "import battlepb \"example_test/proto/cmsg/code/battle\"\n",
                "var _ = &battlepb.RoundMetrics{PassTime: int64(2), Other: struct{PassTime int64}{PassTime: 5}}\n",
                "var _ = battlepb.Other{PassTime: 9}\n",
            ).into(),
            symbols: vec![],
        };
        let mut index = NativeIndex::default();
        let proto = index.index(&schema);
        let expected = proto
            .definitions
            .iter()
            .find(|anchor| {
                anchor.key.starts_with("proto-usages/go/")
                    && anchor.key.ends_with("#RoundMetrics.1")
            })
            .unwrap();
        let go_edges = index.index(&go);
        let matches: Vec<_> = go_edges
            .references
            .iter()
            .filter(|anchor| anchor.key == expected.key)
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].range.start.line, 2);
        assert_eq!(
            matches[0].range.start.character as usize,
            go.text.lines().nth(2).unwrap().find("PassTime:").unwrap()
        );
        assert_eq!(expected.range.start.line, 2);
        assert_eq!(expected.range.start.character, 8);
    }
}

mod generator;
mod managed;
mod managed_index;
mod native_index;
mod proto;

use std::collections::{BTreeMap, VecDeque};

use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, Location, PickItem, Plugin, Position,
    host::{self, Project},
    providers::{Document, Providers},
    register_plugin,
};

const TIMER: &str = "prefetch-proto-usages";
const COMMAND: &str = "find-proto-usages";

#[derive(Default)]
struct ProtoUsages {
    documents: BTreeMap<String, Navigation>,
    pending: VecDeque<(String, usize, u8)>,
    native_index: native_index::NativeIndex,
}

struct Navigation {
    version: u64,
    generation: u64,
    symbols: Vec<proto::Symbol>,
    source: String,
    targets: Option<Vec<Vec<generator::Target>>>,
    references: BTreeMap<usize, Vec<Location>>,
}

impl Navigation {
    fn new(doc: &Document, generation: u64) -> Self {
        Self {
            version: doc.version,
            generation,
            symbols: proto::symbols(&doc.text),
            source: doc.text.clone(),
            targets: None,
            references: BTreeMap::new(),
        }
    }

    fn lookup(
        &mut self,
        project: &Project,
        path: &str,
        index: usize,
    ) -> Result<Vec<Location>, Error> {
        if let Some(locations) = self.references.get(&index) {
            return Ok(locations.clone());
        }
        let targets = self
            .targets
            .get_or_insert_with(|| generator::targets(project, path, &self.source, &self.symbols));
        if targets[index].is_empty() {
            self.targets = None;
            return Err(Error::NotFound(
                "Generated Protobuf declaration was not found in this project.".into(),
            ));
        }
        let mut locations = vec![];
        let mut failure = None;
        let mut answered = false;
        for target in &targets[index] {
            for &at in &target.declarations {
                match project.lsp_references(&target.path, at, 500) {
                    Ok(found) => {
                        answered = true;
                        locations.extend(found);
                    }
                    Err(error) => failure = Some(error),
                }
            }
        }
        if !answered && let Some(error) = failure {
            return Err(error);
        }
        let mut generated = BTreeMap::new();
        locations.retain(|location| {
            !generator::GENERATORS
                .iter()
                .any(|generator| generator.is_generated(&location.path))
                && !*generated.entry(location.path.clone()).or_insert_with(|| {
                    (location.path.ends_with(".java") || location.path.ends_with(".cs"))
                        && project
                            .read_file(&location.path)
                            .ok()
                            .is_some_and(|text| managed::generated_source(&text).is_some())
                })
        });
        locations.sort_by(|a, b| (&a.path, a.range).cmp(&(&b.path, b.range)));
        locations.dedup();
        if failure.is_none() {
            self.references.insert(index, locations.clone());
        }
        Ok(locations)
    }
}

impl ProtoUsages {
    fn document(&mut self, project: &Project, doc: &Document) -> &mut Navigation {
        let generation = project.generation().unwrap_or_default();
        if self
            .documents
            .get(&doc.path)
            .is_none_or(|cached| cached.version != doc.version || cached.generation != generation)
        {
            self.pending.retain(|(path, _, _)| path != &doc.path);
            self.documents
                .insert(doc.path.clone(), Navigation::new(doc, generation));
        }
        self.documents.get_mut(&doc.path).unwrap()
    }

    fn queue_visible(&mut self, invocation: &Invocation) {
        let Some(editor) = invocation
            .editor()
            .filter(|editor| editor.language() == "proto")
        else {
            return;
        };
        let Some(project) = invocation.project() else {
            return;
        };
        let Ok(doc) = editor_snapshot(&editor) else {
            return;
        };
        let visible = editor.visible_lines().ok().flatten();
        let cached = self.document(&project, &doc);
        let indices: Vec<_> = cached
            .symbols
            .iter()
            .enumerate()
            .filter_map(|(index, symbol)| {
                let visible = visible
                    .is_none_or(|(start, end)| (start..=end).contains(&symbol.range.start.line));
                ((symbol.is_type() || visible) && !cached.references.contains_key(&index))
                    .then_some(index)
            })
            .collect();
        for index in indices {
            if !self
                .pending
                .iter()
                .any(|(path, queued, _)| path == &doc.path && *queued == index)
            {
                self.pending.push_back((doc.path.clone(), index, 0));
            }
        }
        self.schedule();
    }

    fn schedule(&self) {
        if !self.pending.is_empty() {
            let _ = host::schedule(TIMER, 250);
        }
    }

    fn prefetch(&mut self) {
        if let Some((path, index, retries)) = self.pending.pop_front()
            && let Some(project) = host::project_of(&path)
            && let Some(cached) = self.documents.get_mut(&path)
            && cached.lookup(&project, &path, index).is_err()
            && retries < 2
        {
            self.pending.push_back((path, index, retries + 1));
        }
        self.schedule();
    }
}

impl Plugin for ProtoUsages {
    fn activate(&mut self, _: &Context) -> Result<(), Error> {
        host::subscribe(EventKind::EditorFocused)?;
        host::subscribe_paths("file-opened", &["**/*.proto"])?;
        host::subscribe_paths("file-saved", &["**/*.proto", "**/*.go"])?;
        host::subscribe_paths("document-changed", &["**/*.proto"])?;
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], invocation: &Invocation) {
        if events
            .iter()
            .any(|event| matches!(event, Event::Timer(id) if id == TIMER))
        {
            self.prefetch();
        }
        if events.iter().any(|event| !matches!(event, Event::Timer(_))) {
            self.queue_visible(invocation);
        }
    }

    fn run_command(
        &mut self,
        id: &str,
        invocation: &Invocation,
        _: Option<&str>,
    ) -> Result<Option<String>, Error> {
        if id != COMMAND {
            return Err(Error::NotFound(id.into()));
        }
        let editor = invocation
            .editor()
            .filter(|editor| editor.language() == "proto")
            .ok_or("Open a .proto file first.")?;
        let project = invocation.project().ok_or("No project is open.")?;
        let doc = editor_snapshot(&editor)?;
        let point = editor
            .selections()?
            .first()
            .map_or(Position::default(), |range| range.start);
        let cached = self.document(&project, &doc);
        let index = proto::at(&cached.symbols, point)
            .ok_or("Place the cursor on a Protobuf message, field or enum name.")?;
        let locations = cached.lookup(&project, &doc.path, index)?;
        let target = match locations.as_slice() {
            [] => {
                return Ok(Some(
                    "No generated-code usages found in this project.".into(),
                ));
            }
            [location] => location,
            _ => {
                let items: Vec<PickItem> = locations
                    .iter()
                    .enumerate()
                    .map(|(index, location)| PickItem {
                        key: index.to_string(),
                        label: format!("{}:{}", location.path, location.range.start.line + 1),
                        description: None,
                    })
                    .collect();
                let Some(choice) =
                    host::pick_at("Generated Code Usages", &doc.path, point.line, &items)?
                else {
                    return Ok(None);
                };
                let index = choice
                    .parse::<usize>()
                    .map_err(|_| Error::Invalid("Invalid usage selection".into()))?;
                locations
                    .get(index)
                    .ok_or_else(|| Error::Invalid("Invalid usage selection".into()))?
            }
        };
        host::open_editor(&target.path, Some(target.range))?;
        Ok(None)
    }
}

impl Providers for ProtoUsages {
    fn definition(&mut self, doc: &Document, point: Position) -> Vec<Location> {
        let Some(project) = host::project_of(&doc.path) else {
            return vec![];
        };
        let cached = self.document(&project, doc);
        let Some(index) = proto::at(&cached.symbols, point) else {
            return vec![];
        };
        if let Some(locations) = cached.references.get(&index) {
            return locations.clone();
        }
        self.pending
            .retain(|(path, queued, _)| path != &doc.path || *queued != index);
        self.pending.push_front((doc.path.clone(), index, 0));
        self.schedule();
        vec![]
    }
}

fn editor_snapshot(editor: &host::TextEditor) -> Result<Document, Error> {
    let snapshot = editor.document()?;
    Ok(Document {
        path: editor.path(),
        language: editor.language(),
        version: snapshot.version,
        text: snapshot.text,
    })
}

impl openidea_plugin::indexing::DocumentIndexer for ProtoUsages {
    fn index(
        &mut self,
        doc: &openidea_plugin::indexing::Document,
    ) -> openidea_plugin::indexing::Edges {
        self.native_index.index(doc)
    }
}

register_plugin!(ProtoUsages, providers, indexing);

#[cfg(test)]
mod tests;

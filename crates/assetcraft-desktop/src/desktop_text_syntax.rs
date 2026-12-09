use std::{ops::Range, path::Path, sync::OnceLock};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

pub(super) const TONES: usize = 7;

pub(super) struct Syntax<'a> {
    set: &'a SyntaxSet,
    parser: ParseState,
    syntax: &'a syntect::parsing::SyntaxReference,
    scope: ScopeStack,
    categories: [Scope; TONES - 1],
}

impl Syntax<'static> {
    pub(super) fn for_path(path: &Path) -> Option<Self> {
        static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "txt" | "text" | "log" | "csv" | "tsv")
            || matches!(
                name.as_str(),
                "readme" | "license" | "copying" | "changelog"
            )
        {
            return None;
        }
        let set = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
        let syntax = set
            .find_syntax_by_extension(&name)
            .or_else(|| set.find_syntax_by_extension(&extension))?;
        Some(Self {
            set,
            parser: ParseState::new(syntax),
            syntax,
            scope: ScopeStack::new(),
            categories: [
                "comment",
                "string",
                "constant",
                "keyword",
                "entity.name",
                "markup",
            ]
            .map(|name| Scope::new(name).expect("valid syntax scope")),
        })
    }
}

impl Syntax<'_> {
    pub(super) fn reset(&mut self) {
        self.parser = ParseState::new(self.syntax);
        self.scope = ScopeStack::new();
    }

    pub(super) fn spans(&mut self, line: &str, visible_bytes: usize) -> Vec<(Range<usize>, usize)> {
        let Ok(changes) = self.parser.parse_line(line, self.set) else {
            return vec![(0..visible_bytes, 0)];
        };
        let mut spans = Vec::new();
        let mut start = 0;
        for (offset, action) in changes {
            let end = offset.min(visible_bytes);
            if end > start {
                spans.push((start..end, self.tone()));
                start = end;
            }
            let _ = self.scope.apply(&action);
        }
        if start < visible_bytes {
            spans.push((start..visible_bytes, self.tone()));
        }
        spans
    }

    fn tone(&self) -> usize {
        self.scope
            .as_slice()
            .iter()
            .rev()
            .find_map(|&scope| {
                self.categories
                    .iter()
                    .position(|prefix| prefix.is_prefix_of(scope))
                    .map(|index| index + 1)
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
#[test]
fn language_extension_selects_the_syntax() {
    let text = "let value = 12; // example\n";
    let mut syntax = Syntax::for_path(Path::new("example.RS")).unwrap();
    let spans = syntax.spans(text, text.len() - 1);
    assert!(
        spans
            .iter()
            .any(|(range, tone)| *tone != 0 && &text[range.clone()] == "12")
    );
    assert!(
        spans
            .iter()
            .any(|(range, tone)| *tone == 1 && text[range.clone()].contains("example"))
    );
    assert!(Syntax::for_path(Path::new("example.txt")).is_none());
}

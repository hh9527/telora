use telora_core::{
    Diagnostic, Loc, SourceDatabase,
    source::{Severity, TextRange},
};
use telora_wasm_gc::{GcDebugEvent, GcDiagnostic, GcInitOrigin, GcSourceLoc};

pub(super) fn source_loc(sources: &SourceDatabase, loc: &GcSourceLoc) -> Option<Loc> {
    let file = sources
        .files()
        .find(|f| f.name.as_ref() == loc.source)?;
    let range = TextRange::new(loc.start.offset, loc.end.offset).ok()?;
    if file.text().slice(range).is_err() {
        return None;
    }
    Some(Loc {
        source: file.id(),
        start: loc.start.offset,
        end: loc.end.offset,
    })
}

pub(super) fn convert(events: Vec<GcDiagnostic>, sources: &SourceDatabase) -> Vec<Diagnostic> {
    convert_with_origins(events, sources)
        .into_iter()
        .map(|(d, _)| d)
        .collect()
}

pub(super) fn convert_with_origins(
    events: Vec<GcDiagnostic>,
    sources: &SourceDatabase,
) -> Vec<(Diagnostic, Option<GcInitOrigin>)> {
    events
        .into_iter()
        .map(|event| {
            let severity = match event.severity {
                0 => Severity::Error,
                1 => Severity::Warning,
                _ => Severity::Info,
            };
            let mut diag = match event.locs.first().and_then(|l| source_loc(sources, l)) {
                Some(loc) => Diagnostic::error(&event.message, loc),
                None => super::error(&event.message),
            };
            diag.severity = severity;
            for subject in event.locs.iter().skip(1) {
                if let Some(loc) = source_loc(sources, subject) {
                    diag.locs.push(loc);
                }
            }
            (diag, event.initialization)
        })
        .collect()
}

pub(super) fn emit_debug_events(events: &[GcDebugEvent]) -> Result<(), String> {
    for event in events {
        eprintln!(
            "{}",
            serde_json::to_string(event).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

pub(super) fn finish_outcome<T>(
    diagnostics: &[Diagnostic],
    sources: &SourceDatabase,
    result: Option<T>,
    trap: Option<String>,
) -> Result<T, String> {
    let mut errors = Vec::new();
    for d in diagnostics {
        let rendered = sources.render(d);
        if d.severity == Severity::Error {
            errors.push(rendered);
        } else {
            eprintln!("{rendered}");
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    if let Some(t) = trap {
        return Err(t);
    }
    result.ok_or_else(|| "WasmGC execution failed without a diagnostic".into())
}

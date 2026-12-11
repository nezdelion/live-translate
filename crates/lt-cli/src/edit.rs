//! `lt config edit`: a draft copy in the editor, applied through the engine.

use std::fs;
use std::path::Path;

use lt_engine::EngineHandle;
use lt_engine::api::{ApiError, Draft};

use crate::{Console, FAILED, OK, fail};

fn discard(path: &Path) {
    // A leftover draft in the temp dir is harmless.
    let _ = fs::remove_file(path);
}

pub async fn edit(engine: &EngineHandle, console: &mut dyn Console) -> u8 {
    let draft = match engine.export_draft().await {
        Ok(draft) => draft,
        Err(e) => return fail(console, &e),
    };
    let file = tempfile::Builder::new()
        .prefix("live-translate-config-")
        .suffix(".toml")
        .tempfile()
        .and_then(|f| f.keep().map_err(|e| e.error));
    let path = match file {
        Ok((_, path)) => path,
        Err(e) => {
            console.err(&format!("error: creating the draft: {e}"));
            return FAILED;
        }
    };
    let mut last = draft.text.clone();
    if let Err(e) = fs::write(&path, &last) {
        console.err(&format!("error: writing the draft: {e}"));
        discard(&path);
        return FAILED;
    }
    loop {
        let edited = console.edit(&path).and_then(|()| fs::read_to_string(&path));
        let text = match edited {
            Ok(text) => text,
            Err(e) => {
                console.err(&format!("error: editing {}: {e}", path.display()));
                discard(&path);
                return FAILED;
            }
        };
        if text == last {
            console.out("no changes");
            discard(&path);
            return OK;
        }
        let applied = engine
            .apply_draft(Draft {
                revision: draft.revision.clone(),
                text: text.clone(),
            })
            .await;
        match applied {
            Ok(()) => {
                console.out("config saved");
                discard(&path);
                return OK;
            }
            Err(ApiError::StaleDraft) => {
                console.err(&format!(
                    "error: the config changed while you edited it; nothing was applied.\n\
                     your draft is kept at {}",
                    path.display()
                ));
                return FAILED;
            }
            Err(e) => {
                console.err(&format!("error: {e}"));
                last = text;
                if !console.ask("reopen the draft to fix it?").unwrap_or(false) {
                    discard(&path);
                    return FAILED;
                }
            }
        }
    }
}

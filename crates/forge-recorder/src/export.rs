//! Run export (D-055): one JSONL file `<run>.forge-run.jsonl` with, in
//! order, a `manifest` line, a `run` line, one `step` line per step and one
//! `patch` line per snapshot that changed files. Applying the patches in
//! order (`git apply`) to the base tree named in the manifest reproduces the
//! run's last snapshot.
//!
//! Patch text is `git diff-tree -p --binary --full-index --no-renames`
//! between consecutive snapshot trees; when it is not UTF-8 it is stored
//! base64-encoded in `patchBase64` instead of `patch`.

use std::path::{Path, PathBuf};

use forge_protocol::recorder::{RecorderExportResult, RunId};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::shadow::{Shadow, ShadowError, ShadowResult, io_err, valid_run_id};

/// Version of the export format.
pub const EXPORT_FORMAT_VERSION: u32 = 1;
/// `format` field of the manifest.
pub const EXPORT_FORMAT: &str = "forge-run";
/// Default cap of one patch (larger ones are marked `truncated`, no text).
pub const EXPORT_MAX_PATCH_BYTES: usize = 64 * 1024 * 1024;

/// One step to export.
#[derive(Debug, Clone)]
pub struct ExportStep {
    /// Step sequence number.
    pub seq: u32,
    /// The step as it should appear in the file (normally the serialized
    /// `StepInfo`).
    pub record: Value,
    /// Tree of the step's snapshot, when one was taken (or unchanged).
    pub tree: Option<String>,
}

/// What to export.
#[derive(Debug, Clone)]
pub struct ExportInput {
    /// Run.
    pub run_id: RunId,
    /// The run (normally the serialized `RunInfo`).
    pub run: Value,
    /// Steps (any order; written by `seq`).
    pub steps: Vec<ExportStep>,
    /// Tree patches start from; the first snapshot tree when absent.
    pub base_tree: Option<String>,
    /// Export time, milliseconds since the Unix epoch.
    pub exported_at_ms: f64,
    /// Patch size cap ([`EXPORT_MAX_PATCH_BYTES`] by default).
    pub max_patch_bytes: usize,
}

/// File name of a run export.
pub fn export_file_name(run: &RunId) -> String {
    format!("{run}.forge-run.jsonl")
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub(crate) fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let idx = |shift: u32| char::from(B64[((n >> shift) & 63) as usize]);
        out.push(idx(18));
        out.push(idx(12));
        out.push(if chunk.len() > 1 { idx(6) } else { '=' });
        out.push(if chunk.len() > 2 { idx(0) } else { '=' });
    }
    out
}

/// Raw patch between trees `a` and `b`, and whether it was cut.
async fn tree_patch(
    shadow: &Shadow,
    a: &str,
    b: &str,
    max: usize,
) -> ShadowResult<(Vec<u8>, bool)> {
    for rev in [a, b] {
        if rev.is_empty() || rev.starts_with('-') {
            return Err(ShadowError::Invalid(format!("tree {rev:?}")));
        }
    }
    Ok(shadow
        .cmd()
        .run_capped(
            [
                "diff-tree",
                "-r",
                "-p",
                "--binary",
                "--full-index",
                "--no-renames",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                a,
                b,
            ],
            max,
        )
        .await?)
}

async fn write_line(
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    path: &Path,
    value: &Value,
) -> ShadowResult<()> {
    let mut line = serde_json::to_vec(value)
        .map_err(|e| io_err("export encoding", std::io::Error::other(e)))?;
    line.push(b'\n');
    file.write_all(&line)
        .await
        .map_err(|e| io_err(path.display(), e))
}

/// Writes the export of `input` into `dest_dir` (created if needed).
pub async fn export_run(
    shadow: &Shadow,
    input: &ExportInput,
    dest_dir: &Path,
) -> ShadowResult<RecorderExportResult> {
    if !valid_run_id(&input.run_id.0) {
        return Err(ShadowError::Invalid(format!("run id {:?}", input.run_id.0)));
    }
    if !dest_dir.is_absolute() {
        return Err(ShadowError::Invalid(format!(
            "export directory {} is not absolute",
            dest_dir.display()
        )));
    }
    tokio::fs::create_dir_all(dest_dir)
        .await
        .map_err(|e| io_err(dest_dir.display(), e))?;
    let name = export_file_name(&input.run_id);
    let final_path: PathBuf = dest_dir.join(&name);
    let tmp_path: PathBuf = dest_dir.join(format!(".{name}.tmp"));

    let mut steps: Vec<&ExportStep> = input.steps.iter().collect();
    steps.sort_by_key(|s| s.seq);
    let base_tree = input
        .base_tree
        .clone()
        .or_else(|| steps.iter().find_map(|s| s.tree.clone()));

    let _gate = shadow.gate_shared().await;
    let result = async {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts
            .open(&tmp_path)
            .await
            .map_err(|e| io_err(tmp_path.display(), e))?;
        let mut w = tokio::io::BufWriter::new(file);
        write_line(
            &mut w,
            &tmp_path,
            &json!({
                "type": "manifest",
                "format": EXPORT_FORMAT,
                "version": EXPORT_FORMAT_VERSION,
                "runId": input.run_id,
                "baseTree": base_tree,
                "exportedAt": input.exported_at_ms,
            }),
        )
        .await?;
        write_line(
            &mut w,
            &tmp_path,
            &json!({ "type": "run", "run": input.run }),
        )
        .await?;
        for s in &steps {
            write_line(
                &mut w,
                &tmp_path,
                &json!({ "type": "step", "seq": s.seq, "step": s.record }),
            )
            .await?;
        }
        let mut prev = base_tree.clone();
        for s in &steps {
            let (Some(from), Some(to)) = (prev.as_deref(), s.tree.as_deref()) else {
                continue;
            };
            if from == to {
                continue;
            }
            let (patch, truncated) = tree_patch(shadow, from, to, input.max_patch_bytes).await?;
            let mut line = json!({
                "type": "patch",
                "seq": s.seq,
                "from": from,
                "to": to,
            });
            if truncated {
                line["truncated"] = json!(true);
            } else {
                match String::from_utf8(patch) {
                    Ok(text) => line["patch"] = json!(text),
                    Err(e) => line["patchBase64"] = json!(base64(e.as_bytes())),
                }
            }
            write_line(&mut w, &tmp_path, &line).await?;
            prev = Some(to.to_owned());
        }
        w.flush().await.map_err(|e| io_err(tmp_path.display(), e))?;
        w.into_inner()
            .sync_all()
            .await
            .map_err(|e| io_err(tmp_path.display(), e))?;
        tokio::fs::rename(&tmp_path, &final_path)
            .await
            .map_err(|e| io_err(final_path.display(), e))?;
        let meta = tokio::fs::metadata(&final_path)
            .await
            .map_err(|e| io_err(final_path.display(), e))?;
        Ok(RecorderExportResult {
            path: final_path.to_string_lossy().into_owned(),
            bytes: u32::try_from(meta.len()).unwrap_or(u32::MAX),
        })
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp_path).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0x00, 0x80]), "/wCA");
    }
}

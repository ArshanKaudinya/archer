//! Splitting a diff into chunks that each fit one model call.

use crate::diff::{FileDiff, Hunk, render};

/// The diff split into chunks, each reviewed by one model call.
pub(super) struct Plan {
    /// Files and pieces of files, in diff order.
    pub(super) chunks: Vec<Vec<FileDiff>>,
    /// The path of every hunk that does not fit even on its own, once per hunk.
    pub(super) too_large: Vec<String>,
}

/// A rough token count for `bytes` of text: code averages about three bytes per token.
pub(super) fn estimate_tokens(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX).div_ceil(3)
}

/// Packs whole files into chunks of at most `capacity` tokens, in diff order. A file that
/// does not fit on its own is split at hunk boundaries. Files without hunks have no code to
/// review and are left out.
pub(super) fn plan(files: &[FileDiff], capacity: u64) -> Plan {
    let mut pieces = Vec::new();
    let mut too_large = Vec::new();
    for file in files.iter().filter(|file| !file.hunks.is_empty()) {
        let tokens = rendered_tokens(file);
        if tokens <= capacity {
            pieces.push((file.clone(), tokens));
        } else {
            split(file, capacity, &mut pieces, &mut too_large);
        }
    }

    let mut chunks = Vec::new();
    let mut chunk = Vec::new();
    let mut used = 0;
    for (piece, tokens) in pieces {
        if !chunk.is_empty() && used + tokens > capacity {
            chunks.push(std::mem::take(&mut chunk));
            used = 0;
        }
        chunk.push(piece);
        used += tokens;
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    Plan { chunks, too_large }
}

/// Cuts `file` into pieces of consecutive hunks that each fit `capacity`.
fn split(
    file: &FileDiff,
    capacity: u64,
    pieces: &mut Vec<(FileDiff, u64)>,
    too_large: &mut Vec<String>,
) {
    let mut piece = with_hunks(file, Vec::new());
    let mut piece_tokens = 0;
    for hunk in &file.hunks {
        piece.hunks.push(hunk.clone());
        let tokens = rendered_tokens(&piece);
        if tokens <= capacity {
            piece_tokens = tokens;
            continue;
        }
        piece.hunks.pop();
        if !piece.hunks.is_empty() {
            pieces.push((with_hunks(file, std::mem::take(&mut piece.hunks)), piece_tokens));
        }
        let alone = with_hunks(file, vec![hunk.clone()]);
        let alone_tokens = rendered_tokens(&alone);
        if alone_tokens <= capacity {
            (piece, piece_tokens) = (alone, alone_tokens);
        } else {
            too_large.push(file.path().to_owned());
        }
    }
    if !piece.hunks.is_empty() {
        pieces.push((piece, piece_tokens));
    }
}

fn with_hunks(file: &FileDiff, hunks: Vec<Hunk>) -> FileDiff {
    FileDiff {
        old_path: file.old_path.clone(),
        new_path: file.new_path.clone(),
        change: file.change,
        binary: file.binary,
        hunks,
    }
}

fn rendered_tokens(file: &FileDiff) -> u64 {
    estimate_tokens(render(std::slice::from_ref(file)).len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::parse;

    fn added(name: &str, body: &str) -> String {
        format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n\
             @@ -0,0 +1,1 @@\n+{body}\n"
        )
    }

    const TWO_HUNKS: &str = "diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n\
        @@ -10,1 +10,1 @@\n-let a = 1;\n+let a = 2;\n\
        @@ -90,1 +90,1 @@\n-let b = 1;\n+let b = 2;\n";

    fn tokens(files: &[FileDiff]) -> u64 {
        files.iter().map(rendered_tokens).sum()
    }

    fn piece(file: &FileDiff, hunk: usize) -> FileDiff {
        with_hunks(file, vec![file.hunks[hunk].clone()])
    }

    #[test]
    fn estimates_three_bytes_per_token_rounding_up() {
        assert_eq!([0, 1, 3, 4].map(estimate_tokens), [0, 1, 1, 2]);
    }

    #[test]
    fn packs_whole_files_in_diff_order() {
        let files = parse(&[added("a", "1"), added("b", "2"), added("c", "3")].concat()).unwrap();

        let plan = plan(&files, tokens(&files[..2]));

        assert_eq!(plan.chunks, [files[..2].to_vec(), files[2..].to_vec()]);
        assert!(plan.too_large.is_empty());
    }

    #[test]
    fn leaves_out_files_without_hunks() {
        let mode_only = "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let files = parse(&[mode_only, &added("a", "1")].concat()).unwrap();

        let plan = plan(&files, u64::MAX);

        assert_eq!(plan.chunks, [files[1..].to_vec()]);
    }

    #[test]
    fn splits_a_file_that_does_not_fit_at_hunk_boundaries() {
        let files = parse(TWO_HUNKS).unwrap();
        let (first, second) = (piece(&files[0], 0), piece(&files[0], 1));
        let capacity = rendered_tokens(&first).max(rendered_tokens(&second));
        assert!(capacity < tokens(&files));

        let plan = plan(&files, capacity);

        assert_eq!(plan.chunks, [vec![first], vec![second]]);
        assert!(plan.too_large.is_empty());
    }

    #[test]
    fn reports_each_hunk_too_large_to_fit_alone() {
        let huge = TWO_HUNKS.replace("+let a = 2;", &format!("+let a = \"{}\";", "x".repeat(300)));
        let files = parse(&huge).unwrap();
        let second = piece(&files[0], 1);

        let plan = plan(&files, rendered_tokens(&second));

        assert_eq!(plan.chunks, [vec![second]]);
        assert_eq!(plan.too_large, ["lib.rs"]);
    }

    #[test]
    fn reports_everything_too_large_when_there_is_no_room() {
        let files = parse(TWO_HUNKS).unwrap();

        let plan = plan(&files, 0);

        assert!(plan.chunks.is_empty());
        assert_eq!(plan.too_large, ["lib.rs", "lib.rs"]);
    }
}

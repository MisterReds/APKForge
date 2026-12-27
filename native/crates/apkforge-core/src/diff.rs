//! Small, bounded previews of source changes for history and agent review.
use crate::{ProjectStore, private_path};
use std::{collections::BTreeMap, io};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub kind: ChangeKind,
    pub old_size: usize,
    pub new_size: usize,
    pub preview: String,
}

impl FileDiff {
    pub fn compare(path: &str, before: Option<&[u8]>, after: Option<&[u8]>) -> Option<Self> {
        if before == after {
            return None;
        }
        let kind = match (before, after) {
            (None, Some(_)) => ChangeKind::Added,
            (Some(_), None) => ChangeKind::Removed,
            _ => ChangeKind::Modified,
        };
        let (old, new) = (before.unwrap_or_default(), after.unwrap_or_default());
        let preview = if private_path(path) {
            "Содержимое скрыто для защиты личных данных".to_owned()
        } else if let (Ok(a), Ok(b)) = (std::str::from_utf8(old), std::str::from_utf8(new)) {
            if a.contains('\0') || b.contains('\0') {
                "Двоичный файл".into()
            } else {
                diff_lines(a, b)
            }
        } else {
            "Двоичный файл".into()
        };
        Some(Self {
            path: path.into(),
            kind,
            old_size: old.len(),
            new_size: new.len(),
            preview,
        })
    }
}

fn diff_lines(a: &str, b: &str) -> String {
    // Skip identical edges without collecting the entire project into lines.
    let mut a = a.split_inclusive('\n').peekable();
    let mut b = b.split_inclusive('\n').peekable();
    let mut line = 1;
    while a.peek().is_some() && a.peek() == b.peek() {
        a.next();
        b.next();
        line += 1;
    }
    const MAX: usize = 300;
    let mut left: Vec<_> = a.take(MAX + 1).collect();
    let mut right: Vec<_> = b.take(MAX + 1).collect();
    let truncated = left.len() > MAX || right.len() > MAX;
    if !truncated {
        while !left.is_empty() && left.last() == right.last() {
            left.pop();
            right.pop();
        }
    }
    let mut view = String::new();
    let (m, n) = (left.len(), right.len());
    let mut lens = vec![vec![0u16; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            lens[i][j] = if left[i] == right[j] {
                1 + lens[i + 1][j + 1]
            } else {
                lens[i][j + 1].max(lens[i + 1][j])
            };
        }
    }
    let (mut i, mut j, mut changes) = (0, 0, 0);
    while i < m || j < n {
        if view.len() >= 8000 || changes >= 80 {
            break;
        }
        let (sign, num, text) = if i < m && j < n && left[i] == right[j] {
            i += 1;
            j += 1;
            continue;
        } else if i < m && (j == n || lens[i + 1][j] >= lens[i][j + 1]) {
            let v = ('-', line + i, left[i]);
            i += 1;
            v
        } else {
            let v = ('+', line + j, right[j]);
            j += 1;
            v
        };
        let mut chars = text.trim_end_matches('\n').chars();
        let mut preview = chars.by_ref().take(200).collect::<String>();
        if chars.next().is_some() {
            preview.push('…');
        }
        if !text.ends_with('\n') {
            preview.push_str(" ⏎∅");
        }
        view.push_str(&format!("{sign} {num}  {preview}\n"));
        changes += 1;
    }
    if truncated || i < m || j < n {
        view.push_str("… Показана часть изменений");
    }
    view
}

impl ProjectStore {
    pub fn diff_snapshot(&self, id: &str, snapshot: &str) -> io::Result<Vec<FileDiff>> {
        let mut old: BTreeMap<String, Vec<u8>> =
            self.snapshot_sources(id, snapshot)?.into_iter().collect();
        let mut result = Vec::new();
        for file in self.project_files(id)? {
            let after = self.read_binary_bounded(id, &file.path, 512 * 1024)?;
            if let Some(diff) =
                FileDiff::compare(&file.path, old.remove(&file.path).as_deref(), Some(&after))
            {
                result.push(diff);
            }
        }
        for (path, bytes) in old {
            if let Some(diff) = FileDiff::compare(&path, Some(&bytes), None) {
                result.push(diff);
            }
        }
        result.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectKind, tests::store};
    use std::fs;
    #[test]
    fn additions_edits_removals_and_corrupt_snapshots() {
        let s = store();
        let id = s.create("Diff", ProjectKind::Html).unwrap().id;
        s.write_text(&id, "index.html", "a\nb\nc\n").unwrap();
        s.write_binary_bounded(&id, "img.png", &[0, 255, 46])
            .unwrap();
        let snap = s.snapshot_native(&id, "до").unwrap();
        assert_eq!(snap.sha256.as_ref().unwrap(), &s.source_hash(&id).unwrap());
        assert!(s.diff_snapshot(&id, &snap.id).unwrap().is_empty());
        fs::remove_file(s.root.join("projects").join(&id).join("img.png")).unwrap();
        s.write_text(&id, "index.html", "a\nновое\nc\n").unwrap();
        s.write_text(&id, ".env", "test hidden").unwrap();
        let diff = s.diff_snapshot(&id, &snap.id).unwrap();
        assert_eq!(diff.len(), 3);
        assert_eq!(diff[0].kind, ChangeKind::Added);
        assert!(!diff[0].preview.contains("test hidden"));
        assert_eq!(diff[1].kind, ChangeKind::Removed);
        assert_eq!(diff[1].preview, "Двоичный файл");
        assert_eq!(diff[2].kind, ChangeKind::Modified);
        assert_eq!(diff[2].preview, "- 2  b\n+ 2  новое\n");
        fs::write(
            s.root
                .join("projects")
                .join(&id)
                .join(".snapshots")
                .join(&snap.id)
                .join("files/index.html"),
            "x\ny\nz\n",
        )
        .unwrap();
        assert!(s.restore_native_snapshot_as_copy(&id, &snap.id).is_err());
        assert!(s.diff_snapshot(&id, &snap.id).is_err());
        assert!(s.delete_snapshot(&id, "../").is_err());
        s.delete_snapshot(&id, &snap.id).unwrap();
        assert!(s.native_snapshots(&id).unwrap().is_empty());
    }

    #[test]
    fn bounded_unicode_and_final_newline() {
        assert!(diff_lines("ф", "ф\n").contains("⏎∅"));
        let huge = "ёж\n".repeat(150000);
        assert!(diff_lines(&huge, "").len() < 9000);
        assert!(diff_lines("", "кат".repeat(160000).as_str()).ends_with("⏎∅\n"));
    }
}

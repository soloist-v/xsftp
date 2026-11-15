use std::collections::HashSet;
use std::path::PathBuf;

use crate::{ClipItem, Error, Result, LOCAL_SESSION_ID};

/// Validate the entire selection before queueing anything; selecting a folder
/// and one of its children should transfer the tree only once.
pub(crate) async fn items(paths: &[PathBuf]) -> Result<Vec<ClipItem>> {
    let mut seen = HashSet::new();
    let mut checked = Vec::new();
    for path in paths {
        if !seen.insert(path.clone()) { continue; }
        if !path.is_absolute() {
            return Err(Error::message("只能传输具有完整路径的本地文件"));
        }
        let name = path.file_name().and_then(|name| name.to_str())
            .filter(|name| !name.is_empty()).ok_or_else(|| Error::message("请选择本地文件或文件夹，不能传输根目录"))?;
        let text = path.to_str().ok_or_else(|| Error::message("本地文件路径包含无法识别的字符"))?;
        let metadata = tokio::fs::metadata(path).await
            .map_err(|error| Error::message(format!("无法读取本地路径 {text}：{error}")))?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(Error::message(format!("不支持传输此本地文件类型：{text}")));
        }
        checked.push((path.clone(), ClipItem {
            session_id: LOCAL_SESSION_ID.into(), path: text.into(), name: name.into(),
            is_dir: metadata.is_dir(), size: metadata.is_file().then_some(metadata.len()),
        }));
    }
    let directories: Vec<_> = checked.iter().filter(|(_, item)| item.is_dir).map(|(path, _)| path).collect();
    Ok(checked.iter().filter(|(path, _)| !directories.iter().any(|parent| {
        *parent != path && path.starts_with(parent)
    })).map(|(_, item)| item.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserves_unicode_names_and_excludes_duplicate_subtrees() {
        let guard = tempfile::tempdir().unwrap();
        let parent = guard.path().join("目录 with spaces");
        let child = parent.join("报告.txt");
        let sibling = guard.path().join("目录 with spaces2");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::write(&child, b"abc").unwrap();
        std::fs::write(&sibling, b"").unwrap();
        let selection = items(&[child.clone(), parent.clone(), child, sibling]).await.unwrap();
        assert_eq!(selection.len(), 2);
        assert_eq!(selection[0].name, "目录 with spaces");
        assert!(selection[0].is_dir);
        assert_eq!(selection[1].name, "目录 with spaces2");
        assert_eq!(selection[1].size, Some(0));
        assert!(selection.iter().all(|item| item.session_id == LOCAL_SESSION_ID));
    }

    #[tokio::test]
    async fn rejects_relative_and_missing_sources() {
        assert!(items(&[PathBuf::from("relative.txt")]).await.is_err());
        let guard = tempfile::tempdir().unwrap();
        assert!(items(&[guard.path().join("missing")]).await.is_err());
        assert!(items(&[]).await.unwrap().is_empty());
    }
}

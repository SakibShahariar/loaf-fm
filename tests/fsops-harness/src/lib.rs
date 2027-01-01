//! Lightweight test harness for the production filesystem transfer engine.
//! It compiles src/fsops.rs directly without pulling the Qt application into
//! the GTK workflow. The two tiny modules below provide only the dependencies
//! fsops needs from the larger application crate.

pub mod message {
    use std::fmt;

    #[derive(Clone, Copy)]
    pub enum MessageKey {
        FsopsErrorCopyIntoSelf,
        FsopsErrorMoveIntoSelf,
        FsopsErrorDestExists,
        FsopsErrorOverlap,
        FsopsErrorSameItem,
    }

    pub struct Message;

    impl Message {
        pub fn key(_key: MessageKey) -> Self {
            Self
        }
    }

    impl fmt::Display for Message {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("filesystem operation rejected")
        }
    }
}

pub mod trash {
    pub fn unescape_mount(value: &str) -> String {
        let bytes = value.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\'
                && i + 3 < bytes.len()
                && bytes[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
            {
                let decoded = bytes[i + 1..i + 4]
                    .iter()
                    .fold(0u16, |acc, c| acc * 8 + (c - b'0') as u16);
                if decoded <= 255 {
                    out.push(decoded as u8);
                    i += 4;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[path = "../../../src/fsops.rs"]
pub mod fsops;


#[cfg(test)]
mod batch_rename_tests {
    use super::fsops;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "loaf-batch-rename-{}-{}",
            std::process::id(),
            label
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn batch_rename_supports_swaps_and_cycles() {
        let dir = temp_dir("swap");
        fs::write(dir.join("a"), b"A").unwrap();
        fs::write(dir.join("b"), b"B").unwrap();
        fsops::batch_rename_pairs(&[
            (dir.join("a"), dir.join("b")),
            (dir.join("b"), dir.join("a")),
        ]).unwrap();
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"B");
        assert_eq!(fs::read(dir.join("b")).unwrap(), b"A");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn batch_rename_rejects_duplicate_or_existing_targets_without_changes() {
        let dir = temp_dir("conflicts");
        fs::write(dir.join("a"), b"A").unwrap();
        fs::write(dir.join("b"), b"B").unwrap();
        fs::write(dir.join("occupied"), b"X").unwrap();
        assert!(fsops::batch_rename_pairs(&[
            (dir.join("a"), dir.join("same")),
            (dir.join("b"), dir.join("same")),
        ]).is_err());
        assert!(fsops::batch_rename_pairs(&[
            (dir.join("a"), dir.join("occupied")),
        ]).is_err());
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"A");
        assert_eq!(fs::read(dir.join("b")).unwrap(), b"B");
        assert_eq!(fs::read(dir.join("occupied")).unwrap(), b"X");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn batch_rename_rolls_back_when_a_late_source_is_missing() {
        let dir = temp_dir("rollback");
        fs::write(dir.join("a"), b"A").unwrap();
        let result = fsops::batch_rename_pairs(&[
            (dir.join("a"), dir.join("renamed")),
            (dir.join("missing"), dir.join("other")),
        ]);
        assert!(result.is_err());
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"A");
        assert!(!dir.join("renamed").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

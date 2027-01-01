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

//! Cached hierarchical disk-allocation scan for the GTK Properties view.
//!
//! The scan counts allocated blocks, deduplicates hard links, never follows
//! symlinks, and does not cross filesystem or nested mount boundaries.
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 3;
const MAX_SEGMENTS: usize = 96;
const MAX_CHILDREN: usize = 24;
const MIN_ARC: f64 = 0.012;
const MAX_ENTRIES: usize = 500;

#[derive(Clone, Debug)]
struct Node {
    parent: Option<usize>,
    name: String,
    path: PathBuf,
    is_dir: bool,
    allocated: u64,
    logical: u64,
    files: u64,
    directories: u64,
    children: Vec<usize>,
    has_error: bool,
}

#[derive(Clone, Debug)]
pub struct Breadcrumb {
    pub node_id: usize,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub node_id: Option<usize>,
    pub name: String,
    pub is_dir: bool,
    pub allocated: u64,
    pub logical: u64,
    pub percent: f64,
    pub files: u64,
    pub directories: u64,
    pub has_error: bool,
    pub omitted: bool,
}

#[derive(Clone, Debug)]
pub struct Ring {
    pub node_id: Option<usize>,
    pub parent_id: usize,
    pub depth: usize,
    pub name: String,
    pub is_dir: bool,
    pub allocated: u64,
    pub start: f64,
    pub end: f64,
    pub color_slot: usize,
}

#[derive(Clone, Debug)]
pub struct Focus {
    pub node_id: usize,
    pub name: String,
    pub path: PathBuf,
    pub allocated: u64,
    pub logical: u64,
    pub files: u64,
    pub directories: u64,
    pub breadcrumbs: Vec<Breadcrumb>,
    pub entries: Vec<Entry>,
    pub rings: Vec<Ring>,
    pub error_count: u64,
}

#[derive(Clone, Debug)]
pub struct DiskUsageTree {
    nodes: Vec<Node>,
    pub error_count: u64,
}

impl DiskUsageTree {
    pub fn scan(root: &Path) -> Result<Self, String> {
        Self::scan_cancellable(root, &|| false).map(|tree| tree.expect("non-cancelled scan"))
    }

    /// Scan off the UI thread and stop promptly when the caller cancels.
    pub fn scan_cancellable(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<Option<Self>, String> {
        Self::scan_with_progress(root, cancelled, &mut |_, _| {})
    }

    pub fn scan_with_progress(
        root: &Path,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Option<Self>, String> {
        if cancelled() { return Ok(None); }
        if !root.is_absolute() {
            return Err("Only absolute local folder paths can be analyzed.".into());
        }
        let metadata = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Choose a real folder, not a file or symbolic link.".into());
        }
        let root = fs::canonicalize(root).map_err(|e| e.to_string())?;
        if let Some((_, fs_type)) = mount_info(&root) {
            if !supports_disk_usage_filesystem(&fs_type) {
                return Err(format!("Disk usage analysis is not supported on the {fs_type} filesystem."));
            }
        }
        let root_meta = fs::symlink_metadata(&root).map_err(|e| e.to_string())?;
        let root_dev = root_meta.dev();
        let nested_mounts = nested_mounts(&root);
        let mut nodes = vec![Node {
            parent: None,
            name: root.file_name().map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty()).unwrap_or_else(|| root.display().to_string()),
            path: root.clone(),
            is_dir: true,
            allocated: 0,
            logical: 0,
            files: 0,
            directories: 0,
            children: Vec::new(),
            has_error: false,
        }];
        let mut seen = HashSet::<(u64, u64)>::new();
        let mut stack = vec![(0usize, root)];
        let mut errors = 0u64;
        let mut visited_entries = 0u64;
        let mut scanned_directories = 0u64;

        while let Some((parent_id, directory)) = stack.pop() {
            scanned_directories = scanned_directories.saturating_add(1);
            progress(visited_entries, scanned_directories);
            if cancelled() { return Ok(None); }
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(_) => {
                    nodes[parent_id].has_error = true;
                    errors += 1;
                    continue;
                }
            };
            for entry in entries {
                if cancelled() { return Ok(None); }
                visited_entries = visited_entries.saturating_add(1);
                if visited_entries % 64 == 0 {
                    progress(visited_entries, scanned_directories);
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        nodes[parent_id].has_error = true;
                        errors += 1;
                        continue;
                    }
                };
                let path = entry.path();
                if nested_mounts.contains(&path) { continue; }
                let meta = match fs::symlink_metadata(&path) {
                    Ok(meta) => meta,
                    Err(_) => {
                        nodes[parent_id].has_error = true;
                        errors += 1;
                        continue;
                    }
                };
                if meta.file_type().is_symlink() || meta.dev() != root_dev { continue; }
                let is_dir = meta.is_dir();
                let is_file = meta.is_file();
                let unique_file = is_file && (meta.nlink() <= 1 || seen.insert((meta.dev(), meta.ino())));
                let allocated = if unique_file { meta.blocks().saturating_mul(512) } else { 0 };
                let logical = if unique_file { meta.len() } else { 0 };
                let id = nodes.len();
                nodes.push(Node {
                    parent: Some(parent_id),
                    name: entry.file_name().to_string_lossy().into_owned(),
                    path: path.clone(),
                    is_dir,
                    allocated,
                    logical,
                    files: if is_file { 1 } else { 0 },
                    directories: if is_dir { 1 } else { 0 },
                    children: Vec::new(),
                    has_error: false,
                });
                nodes[parent_id].children.push(id);
                if is_dir { stack.push((id, path)); }
            }
        }

        progress(visited_entries, scanned_directories);
        // Aggregate totals bottom-up; IDs are allocated after their parents.
        for id in (1..nodes.len()).rev() {
            if cancelled() { return Ok(None); }
            let parent = nodes[id].parent.expect("non-root node has a parent");
            let (allocated, logical, files, directories, has_error) = {
                let node = &nodes[id];
                (node.allocated, node.logical, node.files, node.directories, node.has_error)
            };
            let p = &mut nodes[parent];
            p.allocated = p.allocated.saturating_add(allocated);
            p.logical = p.logical.saturating_add(logical);
            p.files = p.files.saturating_add(files);
            p.directories = p.directories.saturating_add(directories);
            p.has_error |= has_error;
        }
        for index in 0..nodes.len() {
            if cancelled() { return Ok(None); }
            let mut children = std::mem::take(&mut nodes[index].children);
            children.sort_by(|a, b| {
                let a = &nodes[*a];
                let b = &nodes[*b];
                b.allocated.cmp(&a.allocated)
                    .then_with(|| b.logical.cmp(&a.logical))
                    .then_with(|| b.is_dir.cmp(&a.is_dir))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            nodes[index].children = children;
        }
        Ok(Some(Self { nodes, error_count: errors }))
    }

    pub fn focus(&self, requested: usize) -> Focus {
        let id = if self.nodes.get(requested).is_some_and(|n| n.is_dir) { requested } else { 0 };
        let node = &self.nodes[id];
        let mut breadcrumbs = Vec::new();
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            let n = &self.nodes[current];
            breadcrumbs.push(Breadcrumb { node_id: current, name: n.name.clone() });
            cursor = n.parent;
        }
        breadcrumbs.reverse();

        let total = node.allocated;
        let mut entries = Vec::new();
        let mut omitted_count = 0u64;
        let mut omitted_files = 0u64;
        let mut omitted_directories = 0u64;
        let mut omitted_alloc = 0u64;
        let mut omitted_logical = 0u64;
        for &child_id in &node.children {
            let child = &self.nodes[child_id];
            if entries.len() >= MAX_ENTRIES {
                omitted_count += 1;
                omitted_alloc = omitted_alloc.saturating_add(child.allocated);
                omitted_logical = omitted_logical.saturating_add(child.logical);
                if child.is_dir { omitted_directories += 1; } else { omitted_files += 1; }
                continue;
            }
            entries.push(Entry {
                node_id: Some(child_id),
                name: child.name.clone(),
                is_dir: child.is_dir,
                allocated: child.allocated,
                logical: child.logical,
                percent: if total > 0 { child.allocated as f64 * 100.0 / total as f64 } else { 0.0 },
                files: child.files,
                directories: child.directories,
                has_error: child.has_error,
                omitted: false,
            });
        }
        if omitted_count > 0 {
            entries.push(Entry {
                node_id: None,
                name: format!("{omitted_count} more items (summary)"),
                is_dir: false,
                allocated: omitted_alloc,
                logical: omitted_logical,
                percent: if total > 0 { omitted_alloc as f64 * 100.0 / total as f64 } else { 0.0 },
                files: omitted_files,
                directories: omitted_directories,
                has_error: false,
                omitted: true,
            });
        }
        let mut rings = Vec::new();
        if total > 0 {
            self.push_ring(id, total, 0, 0.0, 1.0, None, &mut rings);
        }
        Focus {
            node_id: id,
            name: node.name.clone(),
            path: node.path.clone(),
            allocated: node.allocated,
            logical: node.logical,
            files: node.files,
            directories: node.directories,
            breadcrumbs,
            entries,
            rings,
            error_count: self.error_count,
        }
    }

    fn push_ring(&self, parent_id: usize, root_total: u64, depth: usize,
        span_start: f64, span_end: f64, inherited_slot: Option<usize>, out: &mut Vec<Ring>) {
        if depth >= MAX_DEPTH || out.len() >= MAX_SEGMENTS { return; }
        let parent = &self.nodes[parent_id];
        if parent.allocated == 0 || span_end <= span_start { return; }
        let span = span_end - span_start;
        let mut cursor = span_start;
        let mut other = 0u64;
        let mut emitted = 0usize;
        for (index, child_id) in parent.children.iter().copied().enumerate() {
            let child = &self.nodes[child_id];
            if child.allocated == 0 { continue; }
            let fraction = span * child.allocated as f64 / parent.allocated as f64;
            if out.len() >= MAX_SEGMENTS || emitted >= MAX_CHILDREN || fraction < MIN_ARC {
                other = other.saturating_add(child.allocated);
                continue;
            }
            let end = (cursor + fraction).min(span_end);
            let slot = inherited_slot.unwrap_or(index);
            out.push(Ring {
                node_id: Some(child_id), parent_id, depth, name: child.name.clone(),
                is_dir: child.is_dir, allocated: child.allocated, start: cursor, end,
                color_slot: slot,
            });
            emitted += 1;
            if child.is_dir && depth + 1 < MAX_DEPTH {
                self.push_ring(child_id, root_total, depth + 1, cursor, end, Some(slot), out);
            }
            cursor = end;
        }
        if other > 0 && out.len() < MAX_SEGMENTS && span_end - cursor >= MIN_ARC {
            out.push(Ring {
                node_id: None, parent_id, depth, name: "Other".into(), is_dir: false,
                allocated: other, start: cursor, end: span_end, color_slot: usize::MAX,
            });
        }
        let _ = root_total;
    }
}

fn supports_disk_usage_filesystem(fs_type: &str) -> bool {
    let virtual_fs = loaf_core::trash::is_virtual_fs(fs_type)
        && fs_type != "tmpfs" && fs_type != "overlay";
    let remote_fs = matches!(fs_type,
        "nfs" | "nfs4" | "cifs" | "smb3" | "sshfs" | "davfs" | "9p" | "ceph" | "glusterfs"
    );
    !(virtual_fs || remote_fs || fs_type.starts_with("fuse"))
}

fn parse_mount_table(contents: &str) -> Vec<(PathBuf, String)> {
    contents.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let _device = fields.next()?;
        let mount = PathBuf::from(loaf_core::trash::unescape_mount(fields.next()?));
        let fs_type = fields.next()?.to_string();
        Some((mount, fs_type))
    }).collect()
}

fn mount_info(root: &Path) -> Option<(PathBuf, String)> {
    let contents = fs::read_to_string("/proc/self/mounts").ok()?;
    parse_mount_table(&contents).into_iter()
        .filter(|(mount, _)| root.starts_with(mount))
        .max_by_key(|(mount, _)| mount.components().count())
}

fn nested_mounts(root: &Path) -> HashSet<PathBuf> {
    let contents = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    parse_mount_table(&contents).into_iter()
        .map(|(mount, _)| mount)
        .filter(|mount| mount != root && mount.starts_with(root))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("loaf-gtk-disk-{}-{n}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    #[test]
    fn builds_cached_hierarchy_and_breadcrumbs_without_rescanning() {
        let tmp = Temp::new();
        let nested = tmp.0.join("Nested");
        fs::create_dir_all(nested.join("Deep")).unwrap();
        fs::write(tmp.0.join("root.bin"), vec![1u8; 8192]).unwrap();
        fs::write(nested.join("child.bin"), vec![2u8; 4096]).unwrap();
        fs::write(nested.join("Deep/deep.bin"), vec![3u8; 2048]).unwrap();
        let tree = DiskUsageTree::scan(&tmp.0).unwrap();
        let root = tree.focus(0);
        let nested_entry = root.entries.iter().find(|e| e.name == "Nested").unwrap();
        let nested_id = nested_entry.node_id.unwrap();
        let child = tree.focus(nested_id);
        assert_eq!(child.breadcrumbs.len(), 2);
        assert_eq!(child.breadcrumbs[0].node_id, 0);
        assert_eq!(child.breadcrumbs[1].node_id, nested_id);
        assert_eq!(child.files, 2);
        assert!(child.rings.iter().any(|ring| ring.depth == 0 && ring.name == "Deep"));
        assert!(child.rings.iter().any(|ring| ring.depth == 1 && ring.name == "deep.bin"));
    }

    #[test]
    fn focus_caps_visible_rows_and_preserves_omitted_totals() {
        let tmp = Temp::new();
        for index in 0..(MAX_ENTRIES + 5) {
            fs::write(tmp.0.join(format!("file-{index:04}")), vec![index as u8; 1024]).unwrap();
        }
        let tree = DiskUsageTree::scan(&tmp.0).unwrap();
        let focus = tree.focus(0);
        assert_eq!(focus.entries.len(), MAX_ENTRIES + 1);
        let summary = focus.entries.last().unwrap();
        assert!(summary.omitted);
        assert_eq!(summary.files, 5);
        assert_eq!(summary.directories, 0);
        assert!(summary.name.contains("5 more items"));
        assert_eq!(focus.files, (MAX_ENTRIES + 5) as u64);
    }

    #[test]
    fn ignores_symlinks_and_counts_hardlinks_once() {
        let tmp = Temp::new();
        let file = tmp.0.join("file.bin");
        fs::write(&file, vec![7u8; 8192]).unwrap();
        fs::hard_link(&file, tmp.0.join("hard.bin")).unwrap();
        symlink(&file, tmp.0.join("link.bin")).unwrap();
        let tree = DiskUsageTree::scan(&tmp.0).unwrap();
        let focus = tree.focus(0);
        assert_eq!(focus.files, 2);
        assert_eq!(focus.allocated, fs::metadata(&file).unwrap().blocks() * 512);
        assert_eq!(focus.entries.len(), 2);
    }

    #[test]
    fn progress_callback_reports_monotonic_entry_and_directory_counts() {
        let tmp = Temp::new();
        for index in 0..5 {
            let dir = tmp.0.join(format!("folder-{index}"));
            fs::create_dir_all(&dir).unwrap();
            for file in 0..3 {
                fs::write(dir.join(format!("file-{file}")), vec![file as u8; 1024]).unwrap();
            }
        }
        let mut snapshots = Vec::new();
        let tree = DiskUsageTree::scan_with_progress(&tmp.0, &|| false, &mut |entries, dirs| {
            snapshots.push((entries, dirs));
        }).unwrap();
        assert!(tree.is_some());
        assert!(snapshots.len() > 1);
        assert!(snapshots.windows(2).all(|pair| {
            pair[1].0 >= pair[0].0 && pair[1].1 >= pair[0].1
        }));
        assert_eq!(snapshots.last().copied(), Some((20, 6)));
    }

    #[test]
    fn cancellation_returns_without_a_partial_tree() {
        let tmp = Temp::new();
        for index in 0..30 {
            let dir = tmp.0.join(format!("folder-{index}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("payload"), vec![0u8; 4096]).unwrap();
        }
        assert!(DiskUsageTree::scan_cancellable(&tmp.0, &|| true).unwrap().is_none());
    }

    #[test]
    fn filesystem_support_policy_allows_local_storage_and_rejects_virtual_remote_mounts() {
        for fs_type in ["ext4", "btrfs", "xfs", "tmpfs", "overlay"] {
            assert!(supports_disk_usage_filesystem(fs_type), "{fs_type}");
        }
        for fs_type in ["proc", "sysfs", "devtmpfs", "nfs", "nfs4", "cifs", "smb3", "sshfs", "fuse.sshfs", "davfs", "9p"] {
            assert!(!supports_disk_usage_filesystem(fs_type), "{fs_type}");
        }
    }

    #[test]
    fn mount_table_parser_unescapes_paths_and_matches_component_boundaries() {
        let mounts = parse_mount_table(
            "dev /tmp/root ext4 rw 0 0\nother /tmp/root/sub\\040disk xfs rw 0 0\nnear /tmp/rootish ext4 rw 0 0\n"
        );
        assert_eq!(mounts.len(), 3);
        let root = Path::new("/tmp/root");
        let nested: HashSet<_> = mounts.iter()
            .map(|(mount, _)| mount.clone())
            .filter(|mount| mount != root && mount.starts_with(root))
            .collect();
        assert!(nested.contains(Path::new("/tmp/root/sub disk")));
        assert!(!nested.contains(Path::new("/tmp/rootish")));
        assert_eq!(
            mounts.iter().find(|(mount, _)| mount == Path::new("/tmp/root/sub disk")).unwrap().1,
            "xfs"
        );
    }

    #[test]
    fn rejects_files_and_symbolic_link_roots() {
        let tmp = Temp::new();
        let file = tmp.0.join("file");
        fs::write(&file, b"data").unwrap();
        assert!(DiskUsageTree::scan(&file).is_err());
        let link = tmp.0.join("link");
        symlink(&tmp.0, &link).unwrap();
        assert!(DiskUsageTree::scan(&link).is_err());
    }
}

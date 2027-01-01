use std::collections::HashMap;
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::OnceLock;

static GLYPHS: OnceLock<HashMap<String, u32>> = OnceLock::new();

pub const WEIGHTS: [&str; 6] = ["regular", "bold", "fill", "duotone", "light", "thin"];

pub fn glyphs() -> &'static HashMap<String, u32> {
    GLYPHS.get_or_init(|| {
        let source = include_str!("../assets/phosphor-glyphs.json");
        let values: HashMap<String, u32> = serde_json::from_str(source)
            .expect("bundled Phosphor glyph map must be valid JSON");
        values
    })
}

pub fn codepoint(name: &str) -> Option<char> {
    char::from_u32(*glyphs().get(name)?)
}

pub fn font_family(weight: &str) -> Option<&'static str> {
    match weight {
        "regular" => Some("Phosphor"),
        "bold" => Some("Phosphor-Bold"),
        "fill" => Some("Phosphor-Fill"),
        "duotone" => Some("Phosphor-Duotone"),
        "light" => Some("Phosphor-Light"),
        "thin" => Some("Phosphor-Thin"),
        _ => None,
    }
}

pub fn font_paths() -> Vec<PathBuf> {
    let root = std::env::var_os("LOAF_GTK_ASSET_DIR").map(PathBuf::from).or_else(|| {
        let executable = std::env::current_exe().ok()?;
        let directory = executable.parent()?;
        [
            directory.join("../share/loaf-gtk/assets"),
            directory.join("assets"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"),
        ].into_iter().find(|candidate| candidate.join("fonts/Phosphor.ttf").is_file())
    }).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));
    WEIGHTS.iter().filter_map(|weight| {
        let file = match *weight {
            "regular" => "Phosphor.ttf",
            "bold" => "Phosphor-Bold.ttf",
            "fill" => "Phosphor-Fill.ttf",
            "duotone" => "Phosphor-Duotone.ttf",
            "light" => "Phosphor-Light.ttf",
            "thin" => "Phosphor-Thin.ttf",
            _ => return None,
        };
        Some(root.join("fonts").join(file))
    }).collect()
}

#[cfg(unix)]
pub fn register_fonts() -> usize {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if REGISTERED.swap(true, Ordering::AcqRel) { return 0; }
    if unsafe { FcInit() } == 0 { return 0; }
    let config = unsafe { FcConfigGetCurrent() };
    if config.is_null() { return 0; }
    let mut count = 0;
    for path in font_paths().into_iter().filter(|path| path.is_file()) {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { continue };
        if unsafe { FcConfigAppFontAddFile(config, path.as_ptr().cast()) } != 0 {
            count += 1;
        }
    }
    if count > 0 { unsafe { FcConfigBuildFonts(config); } }
    count
}

#[cfg(not(unix))]
pub fn register_fonts() -> usize { 0 }

#[cfg(unix)]
#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcInit() -> i32;
    fn FcConfigGetCurrent() -> *mut std::ffi::c_void;
    fn FcConfigAppFontAddFile(config: *mut std::ffi::c_void, file: *const u8) -> i32;
    fn FcConfigBuildFonts(config: *mut std::ffi::c_void) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_glyph_map_contains_the_full_qt_catalogue() {
        assert!(glyphs().len() >= 1500);
        assert_eq!(codepoint("house"), Some('\u{e2c2}'));
        assert_eq!(codepoint("not-a-phosphor-icon"), None);
    }

    #[test]
    fn each_qt_weight_maps_to_a_distinct_font_family() {
        let families: Vec<_> = WEIGHTS.iter().map(|weight| font_family(weight).unwrap()).collect();
        assert_eq!(families.len(), 6);
        assert_eq!(families.iter().copied().collect::<std::collections::HashSet<_>>().len(), 6);
        assert_eq!(font_family("ultra"), None);
    }

    #[test]
    fn all_six_bundled_font_files_are_present() {
        let paths = font_paths();
        assert_eq!(paths.len(), 6);
        assert!(paths.iter().all(|path| path.is_file()), "missing bundled font: {:?}", paths);
    }
}

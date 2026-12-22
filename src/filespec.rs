use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::env::Env;
use crate::tables::alias_enums::{AliasLooping, AliasStorage};
use crate::tables::row_alias::RowAlias;
use crate::tables::row_locale::RowLocale;
use crate::tables::row_platform::RowPlatform;

/// A single source file resolved from a `FileSpec` plus its deterministic target
/// name inside the sound asset bank. Corresponds to one asset going into the bank.
#[derive(Debug, Clone)]
pub struct ResolvedFile {
    pub source_path: PathBuf,
    pub target_name: String,
}

/// The source trees a FileSpec is looked up in: `sound_assets\<spec>` for the shared (`all`) locale and
/// `soundloc_assets\<SearchName>\<spec>` for each language. Only languages that have a folder are kept, so a
/// project without localized sounds pays nothing for them.
pub struct AssetRoots {
    shared: PathBuf,
    localized_base: PathBuf,
    /// (SearchName, folder). Several languages can share a SearchName (`english` and `polish` are both `en`).
    localized: Vec<(String, PathBuf)>,
    /// Specs found in both trees, with a file from each; see [`AssetRoots::warnings`].
    both: Mutex<BTreeMap<String, (PathBuf, PathBuf)>>,
}

impl AssetRoots {
    pub fn new(env: &Env, locales: &[RowLocale]) -> Self {
        let localized_base = env.get_source_asset_dir(true);
        let mut localized: Vec<(String, PathBuf)> = Vec::new();
        for locale in locales.iter().filter(|l| !l.is_shared) {
            let dir = localized_base.join(&locale.search_name);
            if !localized
                .iter()
                .any(|(name, _)| *name == locale.search_name)
                && dir.is_dir()
            {
                localized.push((locale.search_name.clone(), dir));
            }
        }
        Self {
            shared: env.get_source_asset_dir(false),
            localized_base,
            localized,
            both: Mutex::default(),
        }
    }

    /// One warning for each spec that is both shared and localized, however many aliases name it.
    pub fn warnings(&self) -> Vec<String> {
        self.both
            .lock()
            .unwrap()
            .iter()
            .map(|(spec, (shared, localized))| {
                format!(
                    "sound '{}' is both shared and localized, so either recording may play: {} and {}. If it differs by language, delete the shared one",
                    spec,
                    shared.display(),
                    localized.display()
                )
            })
            .collect()
    }

    /// The files `spec` names in `language`'s own tree.
    fn own(&self, language: &RowLocale, spec: &str) -> Result<Vec<PathBuf>, String> {
        if language.is_shared {
            return enumerate_sources(&self.shared.join(spec));
        }
        match self
            .localized
            .iter()
            .find(|(name, _)| *name == language.search_name)
        {
            Some((_, dir)) => enumerate_sources(&dir.join(spec)),
            None => Ok(Vec::new()),
        }
    }

    /// The files `spec` names for `language`: empty when only other locales have it, which is normal (the shared
    /// bank has no localized sounds, a language's bank has nothing else). As in Treyarch's converter, a spec that
    /// no locale has is an error. One that is both shared and localized is an error there too, but only a warning
    /// here: before 1.2.0 the shared build failed without a shared copy, so projects have both.
    fn find(&self, language: &RowLocale, spec: &str) -> Result<Vec<PathBuf>, String> {
        let shared = enumerate_sources(&self.shared.join(spec))?;
        let mut localized = None;
        for (_, dir) in &self.localized {
            if let Some(first) = enumerate_sources(&dir.join(spec))?.into_iter().next() {
                localized = Some(first);
                break;
            }
        }
        match (shared.first(), localized) {
            (None, None) => {
                return Err(format!(
                    "no files matched filespec '{}' (looked in {} and each language in {})",
                    spec,
                    self.shared.join(spec).display(),
                    self.localized_base.display()
                ));
            }
            (Some(shared), Some(localized)) => {
                self.both
                    .lock()
                    .unwrap()
                    .insert(spec.to_string(), (shared.clone(), localized));
            }
            _ => {}
        }
        if language.is_shared {
            Ok(shared)
        } else {
            self.own(language, spec)
        }
    }
}

/// Resolve `file_spec` (a path relative to the asset root) to a list of WAV,
/// FLAC or OGG source files, each with a deterministic target filename.
///
/// There are no wildcards: a filespec resolves either to a single file or to
/// every supported file directly inside a directory. The result is empty when
/// the files belong to other locales; see [`AssetRoots::find`].
pub fn expand(
    roots: &AssetRoots,
    alias: &RowAlias,
    platform: &RowPlatform,
    language: &RowLocale,
    file_spec: &str,
    looping_override: Option<AliasLooping>,
) -> Result<Vec<ResolvedFile>, String> {
    if file_spec.is_empty() {
        return Ok(Vec::new());
    }

    let mut sources = roots.find(language, file_spec)?;
    if !language.is_shared
        && let Some(spec) = gendered_spec(alias, file_spec)
    {
        let gendered = roots.own(language, &spec)?;
        if !gendered.is_empty() {
            sources = gendered;
        }
    }

    sources
        .into_iter()
        .map(|source_path| {
            let target_name = build_target_name(
                roots,
                alias,
                platform,
                language,
                &source_path,
                looping_override.as_ref(),
            )?;
            Ok(ResolvedFile {
                source_path,
                target_name,
            })
        })
        .collect()
}

/// Localized player lines name their default recording, `line_d.wav` or `line_d_s.wav`. A row whose third context
/// is `plr_gender` plays `_m` (male) or `_f` (female) in place of `_d` when the language has that recording.
fn gendered_spec(alias: &RowAlias, file_spec: &str) -> Option<String> {
    if alias.context_type_2 != "plr_gender" {
        return None;
    }
    let letter = match alias.context_value_2.as_str() {
        "male" => 'm',
        "female" => 'f',
        _ => return None,
    };
    let (stem, extension) = file_spec.rsplit_once('.')?;
    ["_d", "_d_s"].iter().find_map(|suffix| {
        let base = stem.strip_suffix(suffix)?;
        let suffix = suffix.replacen('d', &letter.to_string(), 1);
        Some(format!("{base}{suffix}.{extension}"))
    })
}

fn is_supported_audio(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["wav", "flac", "ogg"]
            .iter()
            .any(|s| e.eq_ignore_ascii_case(s))
    })
}

/// If `full` is a supported audio file, return [full]. If it's a directory,
/// return every supported audio file inside it (non-recursive). Otherwise, empty.
fn enumerate_sources(full: &Path) -> Result<Vec<PathBuf>, String> {
    if full.is_file() {
        if is_supported_audio(full) {
            return Ok(vec![full.to_path_buf()]);
        }
        return Ok(Vec::new());
    }
    if !full.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(full)
        .map_err(|e| format!("Failed to read dir {}: {}", full.display(), e))?
    {
        let entry = entry.map_err(|e| format!("read_dir entry error: {}", e))?;
        let path = entry.path();
        if is_supported_audio(&path) {
            if entry.file_name().to_string_lossy().contains(' ') {
                return Err(format!("filename contains a space: {}", path.display()));
            }
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Build `{StorageChar}{LoopingChar}{Compression}.{Platform}.snd` appended to
/// the source path relative to its asset root. A localized sound keeps its
/// language folder (`en\vox\line.LN100.pc.snd`), as in Treyarch's banks, so it can
/// never share a name with a shared sound.
fn build_target_name(
    roots: &AssetRoots,
    alias: &RowAlias,
    platform: &RowPlatform,
    language: &RowLocale,
    source: &Path,
    looping_override: Option<&AliasLooping>,
) -> Result<String, String> {
    let storage = alias
        .storage
        .as_ref()
        .ok_or_else(|| "missing Storage".to_string())?;
    let looping = match looping_override {
        Some(looping) => looping,
        None => alias
            .looping
            .as_ref()
            .ok_or_else(|| "missing Looping".to_string())?,
    };
    let compression = alias
        .compression
        .ok_or_else(|| "missing Compression".to_string())?;

    let scaled = language.scale_compression(platform.scale_compression(compression));

    let storage_char = match storage {
        AliasStorage::Loaded => 'L',
        AliasStorage::Streamed => 'S',
        AliasStorage::Primed => 'P',
    };
    let looping_char = match looping {
        AliasLooping::Looping => 'L',
        AliasLooping::Nonlooping => 'N',
    };

    let root = if language.is_shared {
        &roots.shared
    } else {
        &roots.localized_base
    };
    let rel = source
        .strip_prefix(root)
        .map_err(|_| format!("{} isn't inside {}", source.display(), root.display()))?;
    // Canonicalize separators to '\' (the on-disk bank format uses backslashes).
    let mut rel_str = rel.to_string_lossy().replace('/', "\\");
    // Replace the trailing `.wav` (or whatever extension) with the suffix.
    let last_dot = rel_str
        .rfind('.')
        .ok_or_else(|| format!("source path has no extension: {}", source.display()))?;
    // Guard against matching a `.` inside a directory name (e.g. "foo.bar/baz").
    // If the last `.` appears before the last separator, there's no extension.
    let last_sep = rel_str.rfind('\\');
    if last_sep.map(|s| s > last_dot).unwrap_or(false) {
        return Err(format!(
            "source path has no extension: {}",
            source.display()
        ));
    }
    rel_str.truncate(last_dot);
    let suffix = format!(
        ".{}{}{}.{}.snd",
        storage_char, looping_char, scaled, platform.platform
    );
    rel_str.push_str(&suffix);
    Ok(rel_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumeration_ignores_case_and_spaces_above_the_folder() {
        let root = std::env::temp_dir().join(format!("ultrasound filespec {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Call of Duty Black Ops III/sound_assets/zm");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.WAV", "a.flac", "c.Ogg", "notes.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }

        let names = |paths: Vec<PathBuf>| -> Vec<String> {
            paths
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            names(enumerate_sources(&dir).unwrap()),
            ["a.flac", "b.WAV", "c.Ogg"]
        );
        assert_eq!(
            names(enumerate_sources(&dir.join("b.WAV")).unwrap()),
            ["b.WAV"]
        );
        assert!(
            enumerate_sources(&dir.join("notes.txt"))
                .unwrap()
                .is_empty()
        );

        std::fs::write(dir.join("has space.wav"), b"").unwrap();
        let err = enumerate_sources(&dir).unwrap_err();
        assert!(err.contains("has space.wav"), "{err}");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn locale(name: &str, search_name: &str, is_shared: bool) -> RowLocale {
        RowLocale {
            name: name.into(),
            search_name: search_name.into(),
            deploy_name: search_name.into(),
            cache_name: name.into(),
            is_shared,
            compression_scale: 1.0,
        }
    }

    #[test]
    fn a_spec_belongs_to_the_shared_tree_or_to_languages() {
        let root = std::env::temp_dir().join(format!("ultrasound-locales-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in [
            "sound_assets/tone.wav",
            "sound_assets/dup.wav",
            "soundloc_assets/en/dup.wav",
            "soundloc_assets/en/vox/line.wav",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }
        let all = locale("all", "", true);
        let english = locale("english", "en", false);
        let polish = locale("polish", "en", false);
        let french = locale("french", "fr", false);
        let locales = [all.clone(), english.clone(), polish.clone(), french.clone()];
        let base = root.join("soundloc_assets");
        let roots = AssetRoots {
            shared: root.join("sound_assets"),
            localized: vec![("en".into(), base.join("en"))],
            localized_base: base,
            both: Mutex::default(),
        };
        let count = |locale: &RowLocale, spec: &str| roots.find(locale, spec).unwrap().len();

        assert_eq!(count(&all, "tone.wav"), 1);
        assert_eq!(count(&english, "tone.wav"), 0);
        assert_eq!(count(&all, "vox\\line.wav"), 0);
        assert_eq!(count(&english, "vox\\line.wav"), 1);
        assert_eq!(count(&polish, "vox\\line.wav"), 1);
        assert_eq!(count(&french, "vox\\line.wav"), 0);
        for locale in &locales {
            let missing = roots.find(locale, "gone.wav").unwrap_err();
            assert!(missing.contains("no files matched"), "{missing}");
        }

        assert!(roots.warnings().is_empty());
        assert_eq!(count(&all, "dup.wav"), 1);
        assert_eq!(count(&english, "dup.wav"), 1);
        assert_eq!(count(&french, "dup.wav"), 0);
        let warnings = roots.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("'dup.wav' is both shared and localized"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gender_contexts_replace_the_default_recording() {
        let path =
            std::env::temp_dir().join(format!("ultrasound-gender-{}.csv", std::process::id()));
        std::fs::write(
            &path,
            "Name,ContextType2,ContextValue2\na,plr_gender,male\na,plr_gender,female\na,plr_gender,none\na,water,male\n",
        )
        .unwrap();
        let rows: Vec<RowAlias> = crate::tables::load_table_relaxed(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let spec = |row: usize, spec: &str| gendered_spec(&rows[row], spec);

        assert_eq!(spec(0, "vox\\a_d.wav").as_deref(), Some("vox\\a_m.wav"));
        assert_eq!(spec(1, "vox\\a_d_s.wav").as_deref(), Some("vox\\a_f_s.wav"));
        assert_eq!(spec(0, "vox\\a.wav"), None);
        assert_eq!(spec(2, "vox\\a_d.wav"), None);
        assert_eq!(spec(3, "vox\\a_d.wav"), None);
    }
}

//! Icons for packaged (Microsoft Store / MSIX) applications.
//!
//! Packaged apps such as `Emby.Client.WinUI.exe` have an unreadable executable
//! alias under `WindowsApps` and often no Start Menu shortcut, so the regular
//! path and shortcut resolvers cannot supply an icon. This module reads the
//! package repository in `HKCU`, matches an `AppxManifest.xml` application by
//! executable name, and returns the package logo as RGBA.
//!
//! The manifest logo is preferred because its PNG can be decoded directly. If
//! the `WindowsApps` files cannot be read (for example at low integrity), the
//! shell is asked for the application's image through its AppUserModelID:
//! `shell:AppsFolder\<PackageFamilyName>!<AppId>`.
//!
//! The package index is parsed once per session. Only the registry repository
//! and each package's `AppxManifest.xml` are read; the `WindowsApps` directory
//! itself is never enumerated.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ};

use crate::exe_path::{enumerate_subkey, open_registry_key, read_registry_string};
use crate::icons::{decode_png, extract_shell_item_image, IconImage};

/// Per-user package repository; readable without administrator rights.
const PACKAGES_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
/// Registry value holding a package's installation directory.
const PACKAGE_ROOT_VALUE: &str = "PackageRootFolder";
/// Largest manifest logo that is accepted, in pixels.
const MAX_LOGO_SIZE: u32 = 256;
/// Size requested from the shell image factory for the fallback route.
const SHELL_ICON_SIZE: u32 = 64;

/// A decoded icon for a packaged application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconSource {
    /// Straight-alpha RGBA pixels of the icon.
    pub image: IconImage,
    /// Which lookup route produced the image.
    pub route: IconSourceRoute,
    /// Stable identity for the on-disk icon cache.
    ///
    /// It includes file metadata for a manifest logo and the package full name
    /// plus application id for the shell route, so package updates invalidate
    /// the cached image.
    pub cache_identity: String,
    /// Human-readable origin, for logs and diagnostics.
    pub source: String,
}

/// How [`IconSource`] was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSourceRoute {
    /// A PNG logo listed by the package manifest.
    ManifestLogo,
    /// The shell's image for the app's AppUserModelID.
    Shell,
}

/// One `<Application>` element from an `AppxManifest.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestApplication {
    id: String,
    executable: String,
    /// Logo attributes in preference order: 44x44, 150x150, then StoreLogo.
    logos: Vec<String>,
}

/// One installed package and the applications declared in its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageEntry {
    full_name: String,
    root: PathBuf,
    family_name: Option<String>,
    applications: Vec<ManifestApplication>,
}

/// Finds and decodes the icon for a packaged application.
///
/// `process_name` is matched case-insensitively against the `Executable`
/// attribute of every installed package's manifest. The manifest logo is
/// tried first; when no logo can be read or decoded, the shell is asked for
/// the application image by AppUserModelID. Returns `None` when the process is
/// not a packaged app or both routes fail.
pub fn find_packaged_app_icon(process_name: &str) -> Option<IconSource> {
    let process_name = process_name.trim();
    if process_name.is_empty() {
        return None;
    }

    let matches: Vec<(&PackageEntry, &ManifestApplication)> = package_index()
        .iter()
        .flat_map(|package| {
            package
                .applications
                .iter()
                .filter(|application| executable_matches(&application.executable, process_name))
                .map(move |application| (package, application))
        })
        .collect();
    if matches.is_empty() {
        return None;
    }

    for (package, application) in &matches {
        if let Some(source) = manifest_logo_source(package, application) {
            return Some(source);
        }
    }
    for (package, application) in &matches {
        if let Some(source) = shell_icon_source(package, application) {
            return Some(source);
        }
    }
    None
}

/// Returns the session's parsed package index, loading it on first use.
fn package_index() -> &'static [PackageEntry] {
    static INDEX: OnceLock<Vec<PackageEntry>> = OnceLock::new();
    INDEX.get_or_init(load_package_index)
}

/// Enumerates installed packages and parses every readable manifest.
fn load_package_index() -> Vec<PackageEntry> {
    let Some(repository) = open_registry_key(HKEY_CURRENT_USER, PACKAGES_KEY, KEY_READ) else {
        return Vec::new();
    };

    let mut packages = Vec::new();
    let mut index = 0;
    while let Some(full_name) = enumerate_subkey(repository.0, index) {
        index += 1;

        let Some(package_key) = open_registry_key(repository.0, &full_name, KEY_READ) else {
            continue;
        };
        let Some(root) = read_registry_string(package_key.0, PACKAGE_ROOT_VALUE)
            .map(|root| PathBuf::from(root.trim()))
        else {
            continue;
        };
        let Some(manifest) = read_manifest(&root) else {
            continue;
        };
        let applications = parse_manifest(&manifest);
        if applications.is_empty() {
            continue;
        }
        let family_name =
            parse_identity_name(&manifest).and_then(|name| package_family_name(&name, &full_name));
        packages.push(PackageEntry {
            full_name,
            root,
            family_name,
            applications,
        });
    }
    packages
}

/// Reads a package's `AppxManifest.xml` as text.
fn read_manifest(root: &Path) -> Option<String> {
    fs::read_to_string(root.join("AppxManifest.xml")).ok()
}

/// Tries the manifest's logo attributes and returns the first decodable image.
fn manifest_logo_source(
    package: &PackageEntry,
    application: &ManifestApplication,
) -> Option<IconSource> {
    for logo in &application.logos {
        for candidate in logo_candidates(logo) {
            let path = package.root.join(candidate);
            let Some(image) = read_limited_logo(&path) else {
                continue;
            };
            return Some(IconSource {
                image,
                route: IconSourceRoute::ManifestLogo,
                cache_identity: file_cache_identity(&path),
                source: path.display().to_string(),
            });
        }
    }
    None
}

/// Asks the shell for the app image when the manifest logo cannot be read.
fn shell_icon_source(
    package: &PackageEntry,
    application: &ManifestApplication,
) -> Option<IconSource> {
    let family_name = package.family_name.as_deref()?;
    if application.id.trim().is_empty() {
        return None;
    }
    let app_user_model_id = format!("{family_name}!{}", application.id.trim());
    let parsing_name = format!(r"shell:AppsFolder\{app_user_model_id}");
    let image = extract_shell_item_image(&parsing_name, SHELL_ICON_SIZE).ok()?;
    if !has_visible_pixels(&image) {
        return None;
    }
    Some(IconSource {
        image,
        route: IconSourceRoute::Shell,
        cache_identity: format!("shell:{}!{}", package.full_name, application.id.trim()),
        source: parsing_name,
    })
}

/// Reads and decodes a PNG logo, rejecting images larger than 256 pixels or
/// completely transparent images.
fn read_limited_logo(path: &Path) -> Option<IconImage> {
    let bytes = fs::read(path).ok()?;
    let image = decode_png(&bytes)?;
    if image.width == 0
        || image.height == 0
        || image.width > MAX_LOGO_SIZE
        || image.height > MAX_LOGO_SIZE
        || !has_visible_pixels(&image)
    {
        return None;
    }
    Some(image)
}

/// Whether at least one pixel is visible.
///
/// Fully opaque black pixels are visible; an all-transparent image is blank.
fn has_visible_pixels(image: &IconImage) -> bool {
    image
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[3] > 0)
}

/// Returns cache-identity text that changes when the logo file changes.
fn file_cache_identity(path: &Path) -> String {
    let metadata = fs::metadata(path).ok();
    let modified = metadata
        .as_ref()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs());
    let length = metadata.as_ref().map_or(0, fs::Metadata::len);
    format!(
        "file:{}|{modified}|{length}",
        path.to_string_lossy().to_lowercase()
    )
}

/// Returns the manifest logo file names to try for one logo attribute.
///
/// The explicit target-size variants come first, then their unplated forms,
/// then scale variants and finally the plain name. Paths are relative to the
/// package root.
fn logo_candidates(logo: &str) -> Vec<String> {
    let logo = logo.trim();
    if logo.is_empty() || logo.starts_with("ms-resource:") {
        return Vec::new();
    }
    let (base, extension) = split_logo_extension(logo);

    let mut candidates = Vec::with_capacity(10);
    for target_size in ["48", "64", "32"] {
        candidates.push(format!("{base}.targetsize-{target_size}.{extension}"));
    }
    for target_size in ["48", "64", "32"] {
        candidates.push(format!(
            "{base}.targetsize-{target_size}_altform-unplated.{extension}"
        ));
    }
    for scale in ["200", "100", "400"] {
        candidates.push(format!("{base}.scale-{scale}.{extension}"));
    }
    candidates.push(format!("{base}.{extension}"));
    candidates
}

/// Splits a manifest logo path into its base and extension.
///
/// Dots in directory names are not treated as extensions, and a missing
/// extension defaults to `png`.
fn split_logo_extension(logo: &str) -> (String, String) {
    let normalized = logo.replace('/', r"\");
    match normalized.rsplit_once('.') {
        Some((base, extension))
            if !base.is_empty()
                && !extension.is_empty()
                && !extension.contains('\\')
                && extension
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric()) =>
        {
            (base.to_string(), extension.to_string())
        }
        _ => (normalized, "png".to_string()),
    }
}

/// Parses every `<Application>` element from an `AppxManifest.xml` string.
fn parse_manifest(manifest: &str) -> Vec<ManifestApplication> {
    let mut applications = Vec::new();
    let mut cursor = 0;
    while let Some((open_tag, inner, next)) = element_body(manifest, "Application", cursor) {
        cursor = next;
        let executable = attribute_value(open_tag, "Executable")
            .unwrap_or_default()
            .trim()
            .to_string();
        if executable.is_empty() {
            continue;
        }
        let id = attribute_value(open_tag, "Id").unwrap_or_default();
        applications.push(ManifestApplication {
            id,
            executable,
            logos: visual_element_logos(inner),
        });
    }
    applications
}

/// Returns the `Name` attribute of the manifest's `<Identity>` element.
fn parse_identity_name(manifest: &str) -> Option<String> {
    let (open_tag, _, _) = element_body(manifest, "Identity", 0)?;
    attribute_value(open_tag, "Name")
}

/// Returns the logo attributes from the first `<VisualElements>` element.
fn visual_element_logos(inner: &str) -> Vec<String> {
    let Some((open_tag, _, _)) = element_body(inner, "VisualElements", 0) else {
        return Vec::new();
    };
    ["Square44x44Logo", "Square150x150Logo", "StoreLogo"]
        .into_iter()
        .filter_map(|name| attribute_value(open_tag, name))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Returns whether an application `Executable` refers to `process_name`.
///
/// The executable may include a package-relative directory, so both the whole
/// value and its file name are compared case-insensitively.
fn executable_matches(executable: &str, process_name: &str) -> bool {
    let executable = executable.trim();
    if executable.eq_ignore_ascii_case(process_name) {
        return true;
    }
    Path::new(executable)
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case(process_name))
}

/// Builds a package family name from the manifest identity name and package
/// full name (`Name_Version_Architecture_ResourceId_PublisherId`).
fn package_family_name(identity_name: &str, full_name: &str) -> Option<String> {
    let (_, publisher_id) = full_name.rsplit_once('_')?;
    if identity_name.trim().is_empty() || publisher_id.is_empty() {
        return None;
    }
    Some(format!("{}_{}", identity_name.trim(), publisher_id))
}

/// Reads one attribute value from an XML opening tag.
///
/// Attribute names must start after whitespace or `<`, so `Id` does not match
/// inside `Executable` and `Scale200Logo` does not match inside another name.
fn attribute_value(tag: &str, name: &str) -> Option<String> {
    let mut cursor = 0;
    while let Some(relative) = tag[cursor..].find(name) {
        let start = cursor + relative;
        let after = start + name.len();
        let before_ok = tag[..start]
            .chars()
            .next_back()
            .is_some_and(|character| character.is_whitespace() || character == '<');
        let after_ok = tag[after..]
            .chars()
            .next()
            .is_some_and(|character| character.is_whitespace() || character == '=');
        if before_ok && after_ok {
            let rest = tag[after..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                if let Some((body, _)) = quoted_value(rest) {
                    return Some(decode_xml_entities(body));
                }
            }
        }
        cursor = after;
    }
    None
}

/// Splits a quoted or unquoted attribute value off the front of `value`.
fn quoted_value(value: &str) -> Option<(&str, bool)> {
    let first = value.chars().next()?;
    if first == '"' || first == '\'' {
        let body = &value[first.len_utf8()..];
        let end = body.find(first)?;
        return Some((&body[..end], true));
    }
    let end = value
        .find(|character: char| character.is_whitespace() || character == '>' || character == '/')
        .unwrap_or(value.len());
    (end > 0).then(|| (&value[..end], false))
}

/// Decodes the XML entities that can appear in manifest attributes.
fn decode_xml_entities(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Returns the opening tag, inner content, and index after the element.
///
/// The opening tag string includes its attributes. Self-closing elements have
/// empty inner content.
fn element_body<'a>(
    xml: &'a str,
    local_name: &str,
    from: usize,
) -> Option<(&'a str, &'a str, usize)> {
    let (_, end, open_tag, self_closing) = next_open_tag(xml, local_name, from)?;
    if self_closing {
        return Some((open_tag, "", end));
    }
    let (close_start, close_end) = find_close_tag(xml, local_name, end)?;
    Some((open_tag, &xml[end..close_start], close_end))
}

/// Finds the next opening tag whose local name equals `local_name`.
///
/// Returns `(start, end_after_gt, raw_tag, self_closing)`.
fn next_open_tag<'a>(
    xml: &'a str,
    local_name: &str,
    from: usize,
) -> Option<(usize, usize, &'a str, bool)> {
    let mut cursor = from;
    while let Some(relative) = xml[cursor..].find('<') {
        let start = cursor + relative;
        let rest = &xml[start..];
        if rest.starts_with("<!--") {
            cursor = start + 4;
            continue;
        }
        if rest.starts_with("<?") {
            cursor = xml[start..]
                .find("?>")
                .map_or(xml.len(), |offset| start + offset + 2);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("</") {
            cursor = start + 2;
            continue;
        }

        let name_start = start + 1;
        let name_end = xml[name_start..]
            .find(|character: char| {
                character.is_whitespace() || character == '>' || character == '/'
            })
            .map(|offset| name_start + offset)?;
        let qualified_name = &xml[name_start..name_end];
        let name = qualified_name.rsplit(':').next().unwrap_or(qualified_name);
        let tag_end = find_tag_end(xml, name_end)?;
        if name.eq_ignore_ascii_case(local_name) {
            let raw = &xml[start..=tag_end];
            let self_closing = xml[start..tag_end].trim_end().ends_with('/');
            return Some((start, tag_end + 1, raw, self_closing));
        }
        cursor = tag_end + 1;
    }
    None
}

/// Finds the `>` that ends an opening tag, ignoring quoted `>` characters.
fn find_tag_end(xml: &str, from: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, character) in xml[from..].char_indices() {
        match quote {
            Some(current) if character == current => quote = None,
            Some(_) => {}
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character == '>' => return Some(from + offset),
            None => {}
        }
    }
    None
}

/// Finds a closing tag with the given local name at or after `from`.
fn find_close_tag(xml: &str, local_name: &str, from: usize) -> Option<(usize, usize)> {
    let mut cursor = from;
    while let Some(relative) = xml[cursor..].find("</") {
        let start = cursor + relative;
        let name_start = start + 2;
        let name_end = xml[name_start..]
            .find('>')
            .map(|offset| name_start + offset)?;
        let name = xml[name_start..name_end].trim();
        let name = name.rsplit(':').next().unwrap_or(name);
        if name.eq_ignore_ascii_case(local_name) {
            return Some((start, name_end + 1));
        }
        cursor = name_end + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::encode_png;
    use std::sync::atomic::{AtomicU32, Ordering};

    static FIXTURE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <Identity Name="EmbyMedia.EmbyTheater" Publisher="CN=A4924235-B104-49E3-8783-8437E7F0228F" Version="2.317.2.0" ProcessorArchitecture="x64" />
  <Applications>
    <Application Id="App" Executable="Emby.Client.WinUI.exe" EntryPoint="Windows.FullTrustApplication">
      <uap:VisualElements DisplayName="Emby"
          Square150x150Logo="Assets\Logo-TileLargeMedium\Square150x150Logo.png"
          Description="Emby Client Application for Windows"
          BackgroundColor="transparent"
          Square44x44Logo="Assets\Logo-NoMargins\Square44x44Logo.png">
      </uap:VisualElements>
    </Application>
  </Applications>
</Package>
"#;

    /// Temporary fixture directory under `target/test-tmp`, removed on drop.
    struct Fixture {
        path: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-tmp")
                .join(format!(
                    "packaged-apps-{}-{name}-{sequence}",
                    std::process::id()
                ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create fixture directory");
            Self { path }
        }

        fn manifest(&self, text: &str) -> PathBuf {
            let path = self.path.join("AppxManifest.xml");
            fs::write(&path, text).expect("write manifest fixture");
            path
        }

        fn png(&self, relative: &str, width: u32, height: u32, alpha: u8) -> PathBuf {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create logo fixture parent");
            }
            let mut rgba = Vec::with_capacity((width * height * 4) as usize);
            for _ in 0..width * height {
                rgba.extend_from_slice(&[200, 40, 90, alpha]);
            }
            let image = IconImage {
                width,
                height,
                rgba,
            };
            fs::write(&path, encode_png(&image)).expect("write logo fixture");
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn parsed_fixture(fixture: &Fixture) -> Vec<ManifestApplication> {
        let manifest =
            fs::read_to_string(fixture.manifest(MANIFEST)).expect("read manifest fixture");
        parse_manifest(&manifest)
    }

    #[test]
    fn parses_executable_and_logo_preference_from_manifest_file() {
        let fixture = Fixture::new("parse");
        let applications = parsed_fixture(&fixture);

        assert_eq!(applications.len(), 1);
        assert_eq!(applications[0].id, "App");
        assert_eq!(applications[0].executable, "Emby.Client.WinUI.exe");
        assert_eq!(
            applications[0].logos,
            vec![
                r"Assets\Logo-NoMargins\Square44x44Logo.png",
                r"Assets\Logo-TileLargeMedium\Square150x150Logo.png",
            ]
        );
    }

    #[test]
    fn parses_identity_name_and_derives_package_family_name() {
        let fixture = Fixture::new("identity");
        let manifest =
            fs::read_to_string(fixture.manifest(MANIFEST)).expect("read manifest fixture");

        assert_eq!(
            parse_identity_name(&manifest).as_deref(),
            Some("EmbyMedia.EmbyTheater")
        );
        assert_eq!(
            package_family_name(
                "EmbyMedia.EmbyTheater",
                "EmbyMedia.EmbyTheater_2.317.2.0_x64__svmepx4c03f7m"
            )
            .as_deref(),
            Some("EmbyMedia.EmbyTheater_svmepx4c03f7m")
        );
    }

    #[test]
    fn attribute_scanning_does_not_confuse_embedded_names() {
        let fixture = Fixture::new("attributes");
        let applications = parsed_fixture(&fixture);
        let executable = &applications[0].executable;

        assert_eq!(executable, "Emby.Client.WinUI.exe");
        assert_eq!(applications[0].id, "App");
        assert_eq!(
            attribute_value(" Id=\"Other\"", "Id").as_deref(),
            Some("Other")
        );
        assert_eq!(attribute_value(" SomethingId=\"Other\"", "Id"), None);
        assert_eq!(
            attribute_value(" Executable='a.exe'", "Executable").as_deref(),
            Some("a.exe")
        );
    }

    #[test]
    fn logo_candidates_follow_documented_order() {
        let candidates = logo_candidates(r"Assets\Logo-NoMargins\Square44x44Logo.png");

        assert_eq!(
            candidates,
            vec![
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-48.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-64.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-32.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-48_altform-unplated.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-64_altform-unplated.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-32_altform-unplated.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.scale-200.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.scale-100.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.scale-400.png",
                r"Assets\Logo-NoMargins\Square44x44Logo.png",
            ]
        );
        assert!(logo_candidates("ms-resource:Logo").is_empty());
    }

    #[test]
    fn logo_selection_uses_altform_unplated_targetsize() {
        let fixture = Fixture::new("logo-altform");
        fixture.png(
            r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-64_altform-unplated.png",
            64,
            64,
            255,
        );
        let applications = parsed_fixture(&fixture);
        let package = PackageEntry {
            full_name: "EmbyMedia.EmbyTheater_2.317.2.0_x64__svmepx4c03f7m".to_string(),
            root: fixture.path.clone(),
            family_name: Some("EmbyMedia.EmbyTheater_svmepx4c03f7m".to_string()),
            applications: applications.clone(),
        };

        let source = manifest_logo_source(&package, &applications[0]).expect("select logo");
        assert_eq!(source.route, IconSourceRoute::ManifestLogo);
        assert_eq!(source.image.width, 64);
        assert_eq!(source.image.height, 64);
        assert!(source.source.contains("targetsize-64_altform-unplated"));
    }

    #[test]
    fn logo_selection_skips_blank_and_oversized_files() {
        let fixture = Fixture::new("logo-limits");
        fixture.png(
            r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-48.png",
            48,
            48,
            0,
        );
        fixture.png(
            r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-64.png",
            300,
            300,
            255,
        );
        fixture.png(
            r"Assets\Logo-NoMargins\Square44x44Logo.targetsize-32.png",
            32,
            32,
            255,
        );
        let applications = parsed_fixture(&fixture);
        let package = PackageEntry {
            full_name: "EmbyMedia.EmbyTheater_2.317.2.0_x64__svmepx4c03f7m".to_string(),
            root: fixture.path.clone(),
            family_name: Some("EmbyMedia.EmbyTheater_svmepx4c03f7m".to_string()),
            applications: applications.clone(),
        };

        let source = manifest_logo_source(&package, &applications[0]).expect("select logo");
        assert_eq!(source.image.width, 32);
        assert_eq!(source.route, IconSourceRoute::ManifestLogo);
    }

    #[test]
    fn executable_matching_is_case_insensitive_and_accepts_relative_paths() {
        assert!(executable_matches(
            "Emby.Client.WinUI.exe",
            "emby.client.winui.EXE"
        ));
        assert!(executable_matches(
            r"bin\Emby.Client.WinUI.exe",
            "Emby.Client.WinUI.exe"
        ));
        assert!(!executable_matches("Other.exe", "Emby.Client.WinUI.exe"));
        assert!(!executable_matches("", "Emby.Client.WinUI.exe"));
    }

    #[test]
    fn missing_logo_attributes_yield_no_manifest_source() {
        let manifest = r#"<Package><Applications>
            <Application Id="App" Executable="NoLogo.exe" />
        </Applications></Package>"#;
        let applications = parse_manifest(manifest);
        assert_eq!(applications.len(), 1);
        assert!(applications[0].logos.is_empty());
    }

    #[test]
    #[ignore = "writes a machine-specific Store icon report to target/screenshots"]
    fn writes_store_icon_report() {
        let process_name = "Emby.Client.WinUI.exe";
        let exe_path = crate::exe_path::find_exe_path(process_name);
        let matching: Vec<(&PackageEntry, &ManifestApplication)> = package_index()
            .iter()
            .flat_map(|package| {
                package
                    .applications
                    .iter()
                    .filter(|application| executable_matches(&application.executable, process_name))
                    .map(move |application| (package, application))
            })
            .collect();
        let source = find_packaged_app_icon(process_name);

        let mut report = String::new();
        report.push_str("Task 035 Store (MSIX) icon probe\n");
        report.push_str("Machine-specific; generated by the ignored platform test.\n\n");
        report.push_str(&format!("process: {process_name}\n"));
        match &exe_path {
            Some(path) => report.push_str(&format!("find_exe_path: {}\n", path.display())),
            None => report.push_str("find_exe_path: not found\n"),
        }
        report.push_str(&format!(
            "matching package applications: {}\n",
            matching.len()
        ));
        for (package, application) in &matching {
            report.push_str(&format!(
                "  package: {}\n  root: {}\n  family: {}\n  application: Id={} Executable={}\n  logos: {:?}\n",
                package.full_name,
                package.root.display(),
                package.family_name.as_deref().unwrap_or("unknown"),
                application.id,
                application.executable,
                application.logos,
            ));
        }

        if let Some(source) = &source {
            let visible = source
                .image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[3] > 0)
                .count();
            report.push_str(&format!(
                "\nresult: icon found via {:?}\n  source: {}\n  cache identity: {}\n  dimensions: {}x{}\n  visible pixels: {}\n",
                source.route,
                source.source,
                source.cache_identity,
                source.image.width,
                source.image.height,
                visible,
            ));
            let png_path =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots/store-icon-emby.png");
            if let Some(parent) = png_path.parent() {
                fs::create_dir_all(parent).expect("create target/screenshots directory");
            }
            fs::write(&png_path, encode_png(&source.image)).expect("write decoded store icon");
            report.push_str(&format!("  png: {}\n", png_path.display()));
        } else {
            report
                .push_str("\nresult: no icon found (manifest logo and shell routes both failed)\n");
        }

        let report_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots/store-icon.txt");
        if let Some(parent) = report_path.parent() {
            fs::create_dir_all(parent).expect("create target/screenshots directory");
        }
        fs::write(&report_path, report).expect("write store icon report");
    }
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod flam_native;
mod gemini;
mod lif;
mod podcast_rss;
mod story_engine;
mod ui_theme;

use gemini::{GeminiConfig, IMAGE_MODELS, TEXT_MODELS};
use ui_theme::{AppTheme, Palette};
use story_engine::{
    compile_blueprint_to_studio_pack, validate_and_repair_blueprint, ActionNode, AssetEntry,
    CompiledStoryAssets, ControlSettings, Position, StageNode, StoryBlueprint, StoryCharacter,
    StoryGenRequest, StoryPack, StoryScene, StorySimulator, Transition, ValidationReport,
};

use ab_glyph::{FontRef, PxScale};
use anyhow::{Context, Result};
use eframe::egui;
use image::{Rgb, RgbImage};
use imageproc::drawing::draw_text_mut;
use regex::Regex;
use reqwest::blocking::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

fn configure_background_cmd(cmd: &mut Command) {
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

fn get_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn get_app_root_dir() -> PathBuf {
    let exe_dir = get_exe_dir();
    let is_target_profile = exe_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("debug") || n.eq_ignore_ascii_case("release"))
        .unwrap_or(false)
        && exe_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("target"))
            .unwrap_or(false);

    if is_target_profile {
        if let Ok(cwd) = std::env::current_dir() {
            if cwd.join("Cargo.toml").exists() {
                return cwd;
            }
        }
    }
    exe_dir
}

fn get_ffmpeg_bin() -> PathBuf {
    let bin_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let exe_ffmpeg = get_exe_dir().join(bin_name);
    if exe_ffmpeg.exists() {
        return exe_ffmpeg;
    }
    let root_ffmpeg = get_app_root_dir().join(bin_name);
    if root_ffmpeg.exists() {
        return root_ffmpeg;
    }
    PathBuf::from("ffmpeg")
}

fn is_valid_mp3_file(path: &Path, min_bytes: u64) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < min_bytes {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.len() < 4 {
        return false;
    }
    let has_id3 = &bytes[0..3] == b"ID3";
    let has_mpeg_sync = bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0;
    has_id3 || has_mpeg_sync
}

// ============================================================================
// Sélecteur de Voix TTS (Microsoft Edge Neural + Google TTS)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TtsVoice {
    EloiseChild,
    DeniseWarm,
    VivienneStoryteller,
    HenriCalm,
    RemyDynamic,
    GoogleStandard,
}

impl TtsVoice {
    fn all() -> &'static [TtsVoice] {
        &[
            TtsVoice::EloiseChild,
            TtsVoice::DeniseWarm,
            TtsVoice::VivienneStoryteller,
            TtsVoice::HenriCalm,
            TtsVoice::RemyDynamic,
            TtsVoice::GoogleStandard,
        ]
    }

    fn label(&self) -> &'static str {
        match self {
            TtsVoice::EloiseChild => "👧 Éloïse — Voix d'enfant (Microsoft Neural - Recommandé)",
            TtsVoice::DeniseWarm => "👩 Denise — Voix féminine douce (Microsoft Neural)",
            TtsVoice::VivienneStoryteller => "📖 Vivienne — Voix conteuse chaleureuse (Microsoft Neural)",
            TtsVoice::HenriCalm => "👨 Henri — Voix masculine posée (Microsoft Neural)",
            TtsVoice::RemyDynamic => "👦 Rémy — Voix masculine enjouée (Microsoft Neural)",
            TtsVoice::GoogleStandard => "🌐 Google TTS — Voix française standard (Rapide)",
        }
    }

    fn edge_voice_id(&self) -> Option<&'static str> {
        match self {
            TtsVoice::EloiseChild => Some("fr-FR-EloiseNeural"),
            TtsVoice::DeniseWarm => Some("fr-FR-DeniseNeural"),
            TtsVoice::VivienneStoryteller => Some("fr-FR-VivienneMultilingualNeural"),
            TtsVoice::HenriCalm => Some("fr-FR-HenriNeural"),
            TtsVoice::RemyDynamic => Some("fr-FR-RemyMultilingualNeural"),
            TtsVoice::GoogleStandard => None,
        }
    }

    fn cache_key(&self) -> &'static str {
        self.edge_voice_id().unwrap_or("google-fr")
    }
}

// ============================================================================
// Script Passerelle Python vers l'API interne de Lunii.QT (Auto-réparant)
// ============================================================================

const PYTHON_BRIDGE_SCRIPT: &str = r#"import sys
import os
import json
import shutil
import subprocess
import zipfile
from pathlib import Path
from uuid import UUID

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

engine_dir = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, engine_dir)

# Correspondance entre le nom d'import Python et le paquet pip à installer
PKG_MAP = {
    "unidecode": "Unidecode",
    "Crypto": "pycryptodome",
    "xxtea": "xxtea",
    "mutagen": "mutagen",
    "PIL": "Pillow",
    "psutil": "psutil",
    "requests": "requests",
    "usb": "pyusb",
    "libusb_package": "libusb-package",
    "win32api": "pywin32",
    "win32file": "pywin32",
    "wmi": "WMI",
    "py7zr": "py7zr",
    "ffmpeg": "ffmpeg-python",
    "PySide6": "PySide6",
}

def load_lunii_api():
    try:
        import importlib
        import ffmpeg as _ff
        if not hasattr(_ff, "input"):
            subprocess.check_call(
                [sys.executable, "-m", "pip", "uninstall", "-y", "ffmpeg", "ffmpeg-python"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            subprocess.check_call(
                [sys.executable, "-m", "pip", "install", "--prefer-binary", "--force-reinstall", "ffmpeg-python"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for _k in [k for k in list(sys.modules) if k == "ffmpeg" or k.startswith("ffmpeg.")]:
                del sys.modules[_k]
            importlib.invalidate_caches()
    except ModuleNotFoundError:
        pass
    except Exception:
        pass
    for _ in range(5):
        try:
            from pkg.api import devices, stories
            return devices, stories, None
        except ModuleNotFoundError as e:
            missing = getattr(e, "name", "") or str(e).split("'")[-2]
            root_mod = missing.split(".")[0]
            pip_pkg = PKG_MAP.get(root_mod, root_mod)
            try:
                subprocess.check_call(
                    [sys.executable, "-m", "pip", "install", "--prefer-binary", pip_pkg],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
            except Exception as pip_err:
                return None, None, f"Impossible d'installer automatiquement '{pip_pkg}': {pip_err}"
        except Exception as e:
            return None, None, str(e)
    return None, None, "Modules manquants après plusieurs tentatives."

def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "status"
    devices, stories, err = load_lunii_api()
    if err or not devices:
        print(json.dumps({"ok": False, "error": f"Import Lunii.QT API impossible: {err}"}))
        return

    if cmd == "refresh_db":
        try:
            stories.story_load_db(True)
            print(json.dumps({"ok": True, "message": "Base officielle Luniistore mise à jour !"}))
        except Exception as e:
            print(json.dumps({"ok": False, "error": str(e)}))
        return

    try:
        stories.story_load_db(False)
    except Exception:
        pass

    devs = devices.find_devices()
    if not devs:
        print(json.dumps({"ok": True, "connected": False, "message": "Aucune Lunii ou FLAM détectée en USB."}))
        return

    dev_path = devs[0]
    try:
        if hasattr(devices, "is_flam") and devices.is_flam(dev_path):
            from pkg.api.device_flam import FlamDevice
            dev = FlamDevice(dev_path)
            model = "FLAM"
        else:
            from pkg.api.device_lunii import LuniiDevice
            dev = LuniiDevice(dev_path)
            model = "Lunii (Ma Fabrique à Histoires)"
    except Exception as e:
        print(json.dumps({"ok": False, "error": f"Erreur ouverture appareil ({dev_path}): {e}"}))
        return

    bridge_errors = []

    def attach_logger(target_dev):
        sig = getattr(target_dev, "signal_logger", None)
        if sig is None:
            return
        def _on_log(level, msg):
            try:
                text = str(msg).strip()
                if not text:
                    return
                if int(level) >= 30:
                    bridge_errors.append(text)
                if int(level) >= 20:
                    print(f"LOG|{text}", flush=True)
            except Exception:
                pass
        try:
            sig.connect(_on_log)
        except Exception:
            pass

    attach_logger(dev)

    def attach_progress(target_dev, prefix):
        sig = getattr(target_dev, "signal_story_progress", None)
        if sig is None:
            return
        def _on_prog(_name, cur, tot):
            try:
                t = max(1, int(tot))
                c = int(cur) + 1 if int(cur) < t else t
                print(f"PROGRESS|{c}|{t}|{prefix} ({c}/{t})", flush=True)
            except Exception:
                pass
        try:
            sig.connect(_on_prog)
        except Exception:
            pass

    def register_pack_metadata(stories_mod, pkg_path):
        try:
            with zipfile.ZipFile(pkg_path, "r") as zf:
                names = zf.namelist()
                if "uuid.bin" in names and "info.plain" in names:
                    u = UUID(bytes=zf.read("uuid.bin"))
                    lines = [l.strip() for l in zf.read("info.plain").decode("utf-8", errors="ignore").splitlines() if l.strip()]
                    if lines:
                        title = lines[0]
                        desc = lines[-1] if len(lines) > 1 else ""
                        stories_mod.thirdparty_db_add_story(u, title, desc)
                elif "story.json" in names:
                    sj = json.loads(zf.read("story.json").decode("utf-8", errors="ignore"))
                    title = str(sj.get("title") or "").strip()
                    nodes = sj.get("stageNodes") or []
                    if title and nodes and nodes[0].get("uuid"):
                        u = UUID(str(nodes[0]["uuid"]))
                        stories_mod.thirdparty_db_add_story(u, title, "")
        except Exception:
            pass

    if cmd == "rename":
        uuid_str = sys.argv[2]
        new_title = sys.argv[3].strip()
        try:
            stories.thirdparty_db_add_story(UUID(uuid_str), new_title, "")
            print(json.dumps({"ok": True, "message": f"Titre mis à jour : {new_title}"}), flush=True)
        except Exception as e:
            print(json.dumps({"ok": False, "error": f"Impossible de renommer : {e}"}), flush=True)
        return

    if cmd == "import":
        pkg_path = sys.argv[2]
        if model == "FLAM" and pkg_path.lower().endswith(".plain.pk"):
            try:
                with zipfile.ZipFile(pkg_path, "r") as zf:
                    zip_names = zf.namelist()
                    if "uuid.bin" in zip_names:
                        new_uuid = UUID(bytes=zf.read("uuid.bin"))
                        long_uuid = str(new_uuid).lower()
                        story_dir = Path(dev.mount_point).joinpath(f"{dev.STORIES_BASEDIR}{long_uuid}")
                        if str(new_uuid) in dev.stories or story_dir.exists():
                            story_dir.mkdir(parents=True, exist_ok=True)
                            updated = 0
                            skipped = 0
                            removed = 0
                            expected_files = set()
                            total = max(1, len(zip_names))

                            for idx, fname in enumerate(zip_names):
                                if fname in ("uuid.bin", "meta", "thumbnail"):
                                    continue
                                zinfo = zf.getinfo(fname)
                                if zinfo.is_dir():
                                    continue
                                rel = fname.removesuffix(".plain")
                                if rel.endswith(".lua"):
                                    rel = rel[:-4] + ".lsf"
                                expected_files.add(rel.replace("\\", "/"))
                                target = story_dir.joinpath(rel)
                                target.parent.mkdir(parents=True, exist_ok=True)
                                rel_norm = rel.replace("\\", "/")

                                is_enc = fname.endswith(".lua") or fname.endswith(".plain")
                                if is_enc:
                                    data_plain = zf.read(fname)
                                    data_out = dev.cipher(
                                        data_plain,
                                        dev.story_key,
                                        dev.story_iv,
                                        enc_len=len(data_plain),
                                    )
                                    if target.exists() and target.stat().st_size == len(data_out):
                                        if target.read_bytes() == data_out:
                                            skipped += 1
                                            print(f"PROGRESS|{idx+1}|{total}|Mise à jour FLAM ({updated} maj, {skipped} inchangés)", flush=True)
                                            continue
                                    tmp_t = target.with_name(target.name + ".tmp")
                                    tmp_t.write_bytes(data_out)
                                    os.replace(tmp_t, target)
                                    updated += 1
                                elif rel_norm.startswith("sounds/"):
                                    if target.exists() and target.stat().st_size == zinfo.file_size:
                                        skipped += 1
                                        print(f"PROGRESS|{idx+1}|{total}|Mise à jour FLAM ({updated} maj, {skipped} inchangés)", flush=True)
                                        continue
                                    data_out = zf.read(fname)
                                    tmp_t = target.with_name(target.name + ".tmp")
                                    tmp_t.write_bytes(data_out)
                                    os.replace(tmp_t, target)
                                    updated += 1
                                else:
                                    data_out = zf.read(fname)
                                    if target.exists() and target.stat().st_size == len(data_out):
                                        if target.read_bytes() == data_out:
                                            skipped += 1
                                            print(f"PROGRESS|{idx+1}|{total}|Mise à jour FLAM ({updated} maj, {skipped} inchangés)", flush=True)
                                            continue
                                    tmp_t = target.with_name(target.name + ".tmp")
                                    tmp_t.write_bytes(data_out)
                                    os.replace(tmp_t, target)
                                    updated += 1

                                print(f"PROGRESS|{idx+1}|{total}|Mise à jour FLAM ({updated} maj, {skipped} inchangés)", flush=True)

                            for sub_name in ("sounds", "img"):
                                sub_dir = story_dir.joinpath(sub_name)
                                if sub_dir.is_dir():
                                    for p in list(sub_dir.rglob("*")):
                                        if p.is_file():
                                            rel_p = p.relative_to(story_dir).as_posix()
                                            if rel_p not in expected_files:
                                                try:
                                                    p.unlink()
                                                    removed += 1
                                                except Exception:
                                                    pass

                            key_path = story_dir.joinpath("key")
                            if not key_path.exists():
                                key_path.write_bytes(dev.keyfile)

                            if str(new_uuid) not in dev.stories:
                                from pkg.api.stories import Story
                                dev.stories.append(Story(new_uuid))
                            dev.update_pack_index()
                            register_pack_metadata(stories, pkg_path)
                            print(json.dumps({
                                "ok": True,
                                "message": f"⚡ Mise à jour incrémentale FLAM : {updated} copié(s), {skipped} inchangé(s), {removed} supprimé(s) (progression [Lu] conservée !)"
                            }), flush=True)
                            return
            except Exception as e:
                print(json.dumps({"ok": False, "error": f"Erreur mise à jour incrémentale FLAM : {e}"}), flush=True)
                return

        attach_progress(dev, "Transfert USB")
        try:
            res = dev.import_story(pkg_path)
        except Exception as e:
            print(json.dumps({"ok": False, "error": f"Échec de l'import de {os.path.basename(pkg_path)} : {e}"}), flush=True)
            return
        if res:
            register_pack_metadata(stories, pkg_path)
            print(json.dumps({"ok": True, "message": f"Import réussi sur {model} : {os.path.basename(pkg_path)}"}), flush=True)
        else:
            detail = bridge_errors[-1] if bridge_errors else "format non reconnu, histoire déjà présente, FFmpeg manquant ou firmware incompatible"
            print(json.dumps({"ok": False, "error": f"Échec de l'import de {os.path.basename(pkg_path)} : {detail}"}), flush=True)
        return

    if cmd == "remove":
        uuid_str = sys.argv[2]
        res = dev.remove_story(uuid_str)
        print(json.dumps({"ok": bool(res), "message": f"Histoire {uuid_str} supprimée."}), flush=True)
        return

    if cmd == "export":
        uuid_str = sys.argv[2]
        out_dir = sys.argv[3]
        attach_progress(dev, "Export USB")
        res = dev.export_story(uuid_str, out_dir)
        print(json.dumps({"ok": bool(res), "message": f"Histoire exportée vers {out_dir}"}), flush=True)
        return

    story_list = []
    for s in getattr(dev, "stories", []):
        u = str(getattr(s, "uuid", ""))
        name = getattr(s, "name", "")
        if not name or name.startswith("Unknown"):
            try:
                u_obj = getattr(s, "uuid", None)
                meta = None
                if u_obj is not None:
                    meta = (
                        stories.story_db.get(u_obj)
                        or stories.thirdparty_db.get(u_obj)
                        or stories.thirdparty_db.get(u_obj.hex)
                        or stories.thirdparty_db.get(str(u_obj))
                    )
                if meta and meta.get("title"):
                    name = meta["title"]
            except Exception:
                pass
        orig = "Officiel"
        if hasattr(s, "is_official"):
            orig = "Officiel" if s.is_official() else "Custom"
        story_list.append({
            "uuid": u,
            "name": name if name else f"Pack ({u[:8]})",
            "origin": orig,
            "hidden": bool(getattr(s, "hidden", False))
        })

    snu = getattr(dev, "snu_str", str(getattr(dev, "snu", "Inconnu")))
    fw_main = getattr(dev, "fw_main", None)
    if fw_main:
        fw = f"v{fw_main}"
    else:
        fw = f"v{getattr(dev, 'fw_vers_major', '?')}.{getattr(dev, 'fw_vers_minor', '?')}"
    free_mb = 0
    total_mb = 0
    try:
        du = shutil.disk_usage(str(dev_path))
        free_mb = int(du.free // (1024 * 1024))
        total_mb = int(du.total // (1024 * 1024))
    except Exception:
        pass

    print(json.dumps({
        "ok": True,
        "connected": True,
        "mount": str(dev_path),
        "model": model,
        "snu": snu,
        "fw": fw,
        "free_mb": free_mb,
        "total_mb": total_mb,
        "stories": story_list
    }), flush=True)

if __name__ == "__main__":
    main()
"#;

// ============================================================================
// Messages inter-threads
// ============================================================================

#[derive(Clone, Debug, Deserialize)]
struct DeviceStory {
    uuid: String,
    name: String,
    origin: String,
    #[allow(dead_code)]
    hidden: bool,
}

#[derive(Clone, Debug, Deserialize, Default)]
struct DeviceStatus {
    #[allow(dead_code)]
    ok: bool,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    mount: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    snu: String,
    #[serde(default)]
    fw: String,
    #[serde(default)]
    stories: Vec<DeviceStory>,
    #[serde(default)]
    free_mb: u64,
    #[serde(default)]
    total_mb: u64,
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetFormat {
    FlamNative,
    LuniiStudio,
}

impl TargetFormat {
    fn label(&self) -> &'static str {
        match self {
            TargetFormat::FlamNative => "🔥 Natif FLAM Couleur (.plain.pk)",
            TargetFormat::LuniiStudio => "🟢 Lunii Classique / STUdio (.zip)",
        }
    }

    fn extension(&self) -> &'static str {
        match self {
            TargetFormat::FlamNative => "plain.pk",
            TargetFormat::LuniiStudio => "zip",
        }
    }
}

fn replace_pack_extension(path: &Path, fmt: TargetFormat) -> PathBuf {
    let s = path.to_string_lossy();
    let base = s
        .strip_suffix(".plain.pk")
        .or_else(|| s.strip_suffix(".zip"))
        .or_else(|| s.strip_suffix(".pk"))
        .unwrap_or(&s);
    PathBuf::from(format!("{}.{}", base, fmt.extension()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DepsStatus {
    ffmpeg_ok: bool,
    python_ok: bool,
    python_label: String,
    lunii_qt_ok: bool,
}

impl DepsStatus {
    fn all_ready(&self) -> bool {
        self.ffmpeg_ok && self.python_ok && self.lunii_qt_ok
    }

    fn missing_names(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.python_ok {
            missing.push("Python 3");
        }
        if !self.ffmpeg_ok {
            missing.push("FFmpeg");
        }
        if !self.lunii_qt_ok {
            missing.push("Lunii.QT");
        }
        missing
    }
}

enum WorkerEvent {
    Log(String),
    Progress(f32, String),
    TreePreviewUpdated(Vec<String>),
    PackCreated(PathBuf),
    InteractiveStoryReady(StoryBlueprint, ValidationReport),
    RssFeedLoaded(podcast_rss::PodcastFeed),
    RssSearchResults(Vec<podcast_rss::PodcastSearchResult>),
    RssDownloadCompleted {
        dir: PathBuf,
        title: String,
        count: usize,
        open_in_creator: bool,
    },
    DeviceStatusUpdated(DeviceStatus),
    DepsStatusUpdated(DepsStatus),
    Finished,
}

#[derive(Clone)]
struct BuildConfig {
    target_format: TargetFormat,
    pack_title: String,
    input_dir: PathBuf,
    output_zip: PathBuf,
    trim_intro: bool,
    ref_file: Option<PathBuf>,
    ref_start: f64,
    trim_outro: bool,
    outro_sec: f64,
    boost_db: f64,
    voice: TtsVoice,
    ai_folder_images: bool,
    ai_story_images: bool,
    use_gemini_images: bool,
    gemini_api_key: String,
    gemini_image_model: String,
    auto_sync_after_build: bool,
}

// ============================================================================
// 1. Nettoyage chirurgical des titres & Renommage physique des MP3
// ============================================================================

struct ParsedEpisode {
    original_path: PathBuf,
    #[allow(dead_code)]
    collection: String,
    #[allow(dead_code)]
    base_title: String,
    part_number: Option<u32>,
}

fn sanitize_fs_name(name: &str) -> String {
    let invalid = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    name.chars()
        .map(|c| if invalid.contains(&c) { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn to_title_case(s: &str) -> String {
    let small_words = [
        "de", "des", "du", "le", "la", "les", "et", "en", "au", "aux", "sur", "dans", "un", "une",
    ];
    s.to_lowercase()
        .split_whitespace()
        .enumerate()
        .map(|(i, word)| {
            if i > 0 && small_words.contains(&word) {
                word.to_string()
            } else {
                let mut chars = word.chars();
                match chars.next() {
                    None => String::new(),
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_story_title_and_part(raw_stem: &str) -> (Option<String>, String, Option<u32>) {
    let normalized = raw_stem.replace(['–', '—'], "-");

    let re_collection = Regex::new(r"(?i)^.*?COLLECTION\s+(.+?)\s+-\s+").unwrap();
    let re_radio_prefix = Regex::new(
        r"(?i)^[\d\s\-_\.]*(?:ch[eé]rie\s*fm(?:\s*france)?|conte[\s\-]*moi\s*l['’]aventure|podcast)[\s\-_:]*",
    )
    .unwrap();
    let re_leading_num = Regex::new(r"^(\d+[\s\-_\.]+)+").unwrap();

    let re_superfluous_segment = Regex::new(
        r"(?i)^(d['’]après|inspiré|adapté|selon|conte\s+|une\s+histoire|histoire\s+de|écrit\s+par|par\s+les\s+frères|les\s+frères\s+grimm|charles\s+perrault|hans\s+christian|andersen|ch[eé]rie\s*fm|conte[\s\-]*moi)",
    )
    .unwrap();
    let re_inline_author = Regex::new(
        r"(?i)\s*[\(\[-]+\s*(?:d['’]après|inspiré\s+de|adapté\s+de|conte\s+de|selon)\b.*$",
    )
    .unwrap();
    let re_brackets_junk =
        Regex::new(r"(?i)\s*[\(\[](?:version\s+.*|podcast.*|chérie\s*fm.*|audio.*)[\)\]]").unwrap();

    let re_part_explicit = Regex::new(
        r"(?i)[\s,\-\(\[]*(?:partie|part|épisode|episode|ep\.?|volet)\s*(\d+|première|premiere|deuxième|deuxieme|troisième|troisieme|un|deux|trois)[\s\)\]]*$",
    )
    .unwrap();
    let re_part_fraction = Regex::new(r"(?i)[\s,\-\(\[]*(\d+)\s*(?:/|sur)\s*\d+[\s\)\]]*$").unwrap();
    let re_part_words = Regex::new(
        r"(?i)[\s,\-\(\[]*(première|premiere|deuxième|deuxieme|troisième|troisieme)\s+partie[\s\)\]]*$",
    )
    .unwrap();
    let re_part_trailing_num = Regex::new(r"^(.*?\D)\s+([123])$").unwrap();

    let (collection_opt, mut rest) = if let Some(caps) = re_collection.captures(&normalized) {
        let col_raw = caps.get(1).unwrap().as_str().trim();
        let full_end = caps.get(0).unwrap().end();
        (Some(to_title_case(col_raw)), normalized[full_end..].to_string())
    } else {
        (None, normalized)
    };

    rest = re_radio_prefix.replace(&rest, "").to_string();
    rest = re_leading_num.replace(&rest, "").to_string();
    rest = re_brackets_junk.replace_all(&rest, "").to_string();

    let mut kept_segments: Vec<String> = Vec::new();
    for seg in rest.split(" - ") {
        let s = seg.trim();
        if s.is_empty() || re_superfluous_segment.is_match(s) {
            continue;
        }
        let s_clean = re_inline_author.replace(s, "").trim().to_string();
        if !s_clean.is_empty() {
            kept_segments.push(s_clean);
        }
    }

    let mut work_title = if kept_segments.is_empty() {
        re_inline_author.replace(&rest, "").trim().to_string()
    } else {
        kept_segments.join(" - ")
    };

    let parse_part_str = |s: &str| -> u32 {
        match s.to_lowercase().as_str() {
            "1" | "un" | "première" | "premiere" => 1,
            "2" | "deux" | "deuxième" | "deuxieme" => 2,
            "3" | "trois" | "troisième" | "troisieme" => 3,
            other => other.parse::<u32>().unwrap_or(1),
        }
    };

    let mut part_num = None;

    if let Some(caps) = re_part_explicit.captures(&work_title) {
        part_num = Some(parse_part_str(caps.get(1).unwrap().as_str()));
        work_title = work_title[..caps.get(0).unwrap().start()].trim().to_string();
    } else if let Some(caps) = re_part_fraction.captures(&work_title) {
        part_num = Some(parse_part_str(caps.get(1).unwrap().as_str()));
        work_title = work_title[..caps.get(0).unwrap().start()].trim().to_string();
    } else if let Some(caps) = re_part_words.captures(&work_title) {
        part_num = Some(parse_part_str(caps.get(1).unwrap().as_str()));
        work_title = work_title[..caps.get(0).unwrap().start()].trim().to_string();
    } else if let Some(caps) = re_part_trailing_num.captures(&work_title) {
        part_num = Some(parse_part_str(caps.get(2).unwrap().as_str()));
        work_title = caps.get(1).unwrap().as_str().trim().to_string();
    }

    work_title = re_leading_num.replace(&work_title, "").to_string();
    work_title = work_title
        .trim_matches(|c: char| c == '-' || c == '_' || c == ',' || c.is_whitespace())
        .to_string();

    if work_title.is_empty() {
        work_title = "Histoire".to_string();
    }

    (
        collection_opt.map(|c| sanitize_fs_name(&c)),
        sanitize_fs_name(&work_title),
        part_num,
    )
}

fn auto_organize_and_clean_filenames(root_dir: &Path, tx: &Sender<WorkerEvent>) -> Result<()> {
    let mut loose_mp3s = Vec::new();
    for entry in fs::read_dir(root_dir)?.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_file() && path.extension().map(|e| e.eq_ignore_ascii_case("mp3")).unwrap_or(false) {
            loose_mp3s.push(path);
        }
    }

    if !loose_mp3s.is_empty() {
        let _ = tx.send(WorkerEvent::Log(format!(
            "🗂️ Tri et renommage propre de {} fichiers MP3 en vrac...",
            loose_mp3s.len()
        )));

        let re_loose_series = Regex::new(
            r"^(?P<series>.+?)\s+(?P<num>\d{1,2})\s*(?:/|\s)\s*(?P<tot>\d{1,2})\s*(?:[:\-–—]\s*)?(?P<ep>.*)$",
        )
        .unwrap();
        let re_already_numbered = Regex::new(r"^\d{2,3}\s*-\s*.+").unwrap();

        // Passe prioritaire : regroupe les fichiers portant un livre/série + chapitre
        // (ex. "05 - Le Chemin de Traverse (Harry Potter 1, chapitre 5).mp3")
        let mut parsed_series_rows: Vec<(PathBuf, String, String, Option<u32>, String)> =
            Vec::new();
        let mut series_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut series_max_num: BTreeMap<String, u32> = BTreeMap::new();
        for path in &loose_mp3s {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
            if let Some((series, ep_num, ep_title)) =
                podcast_rss::parse_series_from_rss_title(&stem)
            {
                let key = podcast_rss::fold_french_accents(&series);
                *series_counts.entry(key.clone()).or_insert(0) += 1;
                if let Some(n) = ep_num {
                    let cur = series_max_num.entry(key.clone()).or_insert(0);
                    if n > *cur {
                        *cur = n;
                    }
                }
                parsed_series_rows.push((path.clone(), key, series, ep_num, ep_title));
            }
        }

        let mut moved_paths: HashSet<PathBuf> = HashSet::new();
        for (path, key, series, ep_num, ep_title) in parsed_series_rows {
            let count = series_counts.get(&key).copied().unwrap_or(0);
            if count < 2 {
                continue;
            }
            let max_num = series_max_num
                .get(&key)
                .copied()
                .unwrap_or(count as u32)
                .max(count as u32);
            let pad = if max_num >= 100 { 3 } else { 2 };
            let clean_series = sanitize_fs_name(&series);
            let clean_ep = sanitize_fs_name(&ep_title);
            let target_name = match ep_num {
                Some(n) => format!("{:0width$} - {}.mp3", n, clean_ep, width = pad),
                None => format!("{}.mp3", clean_ep),
            };
            let series_dir = root_dir.join(&clean_series);
            fs::create_dir_all(&series_dir)?;
            let target_path = series_dir.join(&target_name);
            if target_path.exists() {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "⚠️ Doublon détecté ignoré : \"{}\"",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )));
            } else {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "  📂 [{}] -> {}",
                    clean_series, target_name
                )));
                let _ = fs::rename(&path, &target_path);
            }
            moved_paths.insert(path);
        }

        let mut remaining_mp3s = Vec::new();
        for path in loose_mp3s {
            if moved_paths.contains(&path) {
                continue;
            }
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
            if re_already_numbered.is_match(stem.trim()) {
                continue;
            }
            if let Some(caps) = re_loose_series.captures(stem.trim()) {
                let n = caps.name("num").and_then(|m| m.as_str().parse::<u32>().ok());
                let t = caps.name("tot").and_then(|m| m.as_str().parse::<u32>().ok());
                if let (Some(num), Some(tot)) = (n, t) {
                    if tot >= 2 && num >= 1 && num <= tot && tot <= 99 {
                        let series = sanitize_fs_name(caps.name("series").unwrap().as_str());
                        let ep_raw = caps.name("ep").map(|m| m.as_str().trim()).unwrap_or("");
                        let ep_title = if ep_raw.is_empty() {
                            format!("Épisode {}", num)
                        } else {
                            sanitize_fs_name(ep_raw)
                        };
                        if series.chars().count() >= 3 {
                            let series_dir = root_dir.join(&series);
                            fs::create_dir_all(&series_dir)?;
                            let target_name = format!("{:02} - {}.mp3", num, ep_title);
                            let target_path = series_dir.join(&target_name);
                            if target_path.exists() {
                                let _ = tx.send(WorkerEvent::Log(format!(
                                    "⚠️ Doublon détecté ignoré : \"{}\"",
                                    stem
                                )));
                            } else {
                                let _ = tx.send(WorkerEvent::Log(format!(
                                    "  📂 [{}] -> {}",
                                    series, target_name
                                )));
                                let _ = fs::rename(&path, &target_path);
                            }
                            continue;
                        }
                    }
                }
            }
            remaining_mp3s.push(path);
        }

        let mut groups: BTreeMap<(Option<String>, String), Vec<ParsedEpisode>> = BTreeMap::new();
        for path in remaining_mp3s {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let (col_opt, base_title, part_number) = clean_story_title_and_part(&stem);
            let collection = col_opt.clone().unwrap_or_default();
            groups
                .entry((col_opt, base_title.clone()))
                .or_default()
                .push(ParsedEpisode {
                    original_path: path,
                    collection,
                    base_title,
                    part_number,
                });
        }

        for ((col_opt, base_title), mut episodes) in groups {
            let target_base_dir = if let Some(ref col) = col_opt {
                let d = root_dir.join(col);
                fs::create_dir_all(&d)?;
                d
            } else {
                root_dir.to_path_buf()
            };

            if episodes.len() == 1 {
                let ep = &episodes[0];
                let target_path = target_base_dir.join(format!("{}.mp3", base_title));
                if ep.original_path != target_path && !target_path.exists() {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "  ✨ {} -> {}.mp3",
                        col_opt.as_deref().unwrap_or("Racine"),
                        base_title
                    )));
                    let _ = fs::rename(&ep.original_path, &target_path);
                }
            } else if episodes.iter().all(|e| e.part_number.is_none()) {
                // Doublons sans numéro de partie explicite : ne pas inventer de "Partie 1 / Partie 2"
                let first = &episodes[0];
                let target_path = target_base_dir.join(format!("{}.mp3", base_title));
                if first.original_path != target_path && !target_path.exists() {
                    let _ = fs::rename(&first.original_path, &target_path);
                }
                for dup in &episodes[1..] {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "⚠️ Doublon détecté ignoré : \"{}\" (même titre sans numéro de partie)",
                        dup.original_path.file_name().unwrap_or_default().to_string_lossy()
                    )));
                }
            } else {
                let story_dir = target_base_dir.join(&base_title);
                fs::create_dir_all(&story_dir)?;

                episodes.sort_by(|a, b| {
                    a.part_number
                        .unwrap_or(99)
                        .cmp(&b.part_number.unwrap_or(99))
                        .then_with(|| a.original_path.cmp(&b.original_path))
                });

                for (idx, ep) in episodes.iter().enumerate() {
                    let part_idx = idx + 1;
                    let target_name = format!("{:02} - Partie {}.mp3", part_idx, part_idx);
                    let target_path = story_dir.join(&target_name);
                    if !target_path.exists() {
                        let _ = tx.send(WorkerEvent::Log(format!(
                            "  ✨ [{}] -> {}",
                            base_title, target_name
                        )));
                        let _ = fs::rename(&ep.original_path, &target_path);
                    }
                }
            }
        }
    }

    clean_existing_subfolders_recursively(root_dir, tx)?;
    Ok(())
}

fn clean_existing_subfolders_recursively(dir: &Path, tx: &Sender<WorkerEvent>) -> Result<()> {
    let entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();

    for entry in entries {
        let path = entry.path();
        let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if file_name.starts_with('.') {
            continue;
        }

        if path.is_dir() {
            clean_existing_subfolders_recursively(&path, tx)?;
        } else if path.extension().map(|e| e.eq_ignore_ascii_case("mp3")).unwrap_or(false) {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();

            let re_already_part = Regex::new(r"(?i)^(?:\d+\s*-\s*)?partie\s+\d+$").unwrap();
            let re_already_numbered = Regex::new(r"^\d{2,3}\s*-\s*.+").unwrap();
            if re_already_part.is_match(stem.trim()) || re_already_numbered.is_match(stem.trim()) {
                continue;
            }

            let (_, clean_base, part_opt) = clean_story_title_and_part(&stem);
            let new_stem = if let Some(p) = part_opt {
                format!("{} - Partie {}", clean_base, p)
            } else {
                clean_base
            };

            if !new_stem.is_empty() && new_stem != stem {
                let new_path = path.with_file_name(format!("{}.mp3", new_stem));
                if !new_path.exists() {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "🏷️ Renommé : \"{}.mp3\" -> \"{}.mp3\"",
                        stem, new_stem
                    )));
                    let _ = fs::rename(&path, &new_path);
                }
            }
        }
    }
    Ok(())
}

fn collect_mp3_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_mp3_files_recursive(&path, out);
        } else if path.extension().map(|e| e.eq_ignore_ascii_case("mp3")).unwrap_or(false) {
            out.push(path);
        }
    }
}

fn remove_empty_subdirs(dir: &Path, root: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.filter_map(|e| e.ok()) {
        let p = entry.path();
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if name.starts_with('.') || !p.is_dir() {
            continue;
        }
        remove_empty_subdirs(&p, root);
        if p != root {
            if let Ok(mut inner) = fs::read_dir(&p) {
                if inner.next().is_none() {
                    let _ = fs::remove_dir(&p);
                }
            }
        }
    }
}

fn organize_local_folder_by_themes(
    root_dir: &Path,
    themes: &[String],
    gemini_cfg: &GeminiConfig,
    tx: &Sender<WorkerEvent>,
) -> Result<()> {
    let mut files = Vec::new();
    collect_mp3_files_recursive(root_dir, &mut files);
    if files.is_empty() {
        let _ = tx.send(WorkerEvent::Log("ℹ️ Aucun fichier MP3 trouvé à classer.".into()));
        return Ok(());
    }

    let dup_dir = root_dir.join(".doublons_ignores");
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut unique_files: Vec<(PathBuf, String)> = Vec::new();
    let mut dup_count = 0usize;

    for path in files {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let key = podcast_rss::canonical_episode_dedup_key(&stem);
        if !key.is_empty() && !seen_keys.insert(key) {
            fs::create_dir_all(&dup_dir)?;
            let mut dest = dup_dir.join(path.file_name().unwrap_or_default());
            if dest.exists() {
                dest = dup_dir.join(format!("{}_{}.mp3", stem, dup_count + 1));
            }
            if fs::rename(&path, &dest).is_ok() {
                dup_count += 1;
                let _ = tx.send(WorkerEvent::Log(format!(
                    "🧹 Doublon déplacé vers .doublons_ignores : \"{}\"",
                    stem
                )));
            }
            continue;
        }
        unique_files.push((path, stem));
    }

    let _ = tx.send(WorkerEvent::Log(format!(
        "🧠 Classement thématique de {} histoires ({} doublons écartés)...",
        unique_files.len(),
        dup_count
    )));

    let mut ai_map: HashMap<usize, String> = HashMap::new();
    if !gemini_cfg.api_key.trim().is_empty() {
        let _ = tx.send(WorkerEvent::Progress(
            0.35,
            "🧠 Classification intelligente via Gemini Texte...".into(),
        ));
        let client = Client::builder().timeout(Duration::from_secs(90)).build()?;
        let items: Vec<(usize, String)> = unique_files
            .iter()
            .enumerate()
            .map(|(i, (_, stem))| (i, stem.clone()))
            .collect();
        match gemini::classify_titles_into_themes(&client, gemini_cfg, &items, themes) {
            Ok(m) => {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "✨ Gemini Texte a classé {} / {} histoires.",
                    m.len(),
                    unique_files.len()
                )));
                ai_map = m;
            }
            Err(e) => {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "⚠️ Gemini indisponible ({}) — classement par mots-clés hors-ligne utilisé.",
                    e
                )));
            }
        }
    }

    let re_base = Regex::new(r"(?i)\s*-\s*partie\s+\d+\s*$").unwrap();
    let mut rows: Vec<(PathBuf, String, String, String)> = Vec::with_capacity(unique_files.len());
    for (idx, (path, stem)) in unique_files.into_iter().enumerate() {
        let clean_name = podcast_rss::clean_display_story_filename(&stem);
        let theme = ai_map
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| podcast_rss::classify_theme_offline(&stem, "", themes));
        let base = podcast_rss::fold_french_accents(&re_base.replace(&clean_name, ""));
        rows.push((path, theme, base, clean_name));
    }

    let mut base_theme: HashMap<String, String> = HashMap::new();
    for (_, theme, base, _) in &rows {
        if !base.is_empty() {
            base_theme.entry(base.clone()).or_insert_with(|| theme.clone());
        }
    }
    for (_, theme, base, _) in &mut rows {
        if let Some(unified) = base_theme.get(base) {
            *theme = unified.clone();
        }
    }

    let mut moved = 0usize;
    let mut theme_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (src, theme, _, clean_name) in rows {
        let theme_dir = root_dir.join(sanitize_fs_name(&theme));
        fs::create_dir_all(&theme_dir)?;
        let dst = theme_dir.join(format!("{}.mp3", sanitize_fs_name(&clean_name)));
        *theme_counts.entry(theme).or_insert(0) += 1;
        if src != dst && !dst.exists() {
            if fs::rename(&src, &dst).is_ok() {
                moved += 1;
            }
        }
    }

    remove_empty_subdirs(root_dir, root_dir);
    let summary = theme_counts
        .iter()
        .map(|(t, c)| format!("{} ({})", t, c))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = tx.send(WorkerEvent::Log(format!(
        "✅ Classement terminé ({} fichiers déplacés) : {}",
        moved, summary
    )));
    Ok(())
}

fn build_tree_preview(dir: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let indent = "    ".repeat(depth);
        if path.is_dir() {
            out.push(format!("{}📂 {}", indent, name));
            build_tree_preview(&path, depth + 1, out);
        } else if path.extension().map(|e| e.eq_ignore_ascii_case("mp3")).unwrap_or(false) {
            out.push(format!("{}🎵 {}", indent, name));
        }
    }
}

// ============================================================================
// 2. Analyseur de Forme d'Onde + Boost Audio FFmpeg
// ============================================================================

const WINDOW_SEC: f64 = 0.05;
const MAX_SCAN_INTRO_SEC: f64 = 95.0;

struct WaveformTrimmer {
    trim_intro: bool,
    ref_jingle_envelope: Option<Vec<f32>>,
    trim_outro: bool,
    outro_sec: f64,
    boost_db: f64,
    has_ffmpeg: bool,
    cache_signature: String,
}

impl WaveformTrimmer {
    fn new(
        trim_intro: bool,
        ref_file: Option<&Path>,
        ref_start: f64,
        trim_outro: bool,
        outro_sec: f64,
        boost_db: f64,
    ) -> Result<Self> {
        let mut ff_check = Command::new(get_ffmpeg_bin());
        configure_background_cmd(&mut ff_check);
        let has_ffmpeg = ff_check
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        let ref_sig = match ref_file {
            Some(p) if trim_intro && p.exists() => {
                let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                format!("ref:{}:{}:{:.2}", p.to_string_lossy(), len, ref_start)
            }
            _ => "noref".to_string(),
        };
        let cache_signature = format!(
            "v4_{}_{}_{}_{:.0}_{:.1}",
            trim_intro, ref_sig, trim_outro, outro_sec, boost_db
        );

        let mut trimmer = Self {
            trim_intro,
            ref_jingle_envelope: None,
            trim_outro,
            outro_sec,
            boost_db,
            has_ffmpeg,
            cache_signature,
        };

        if trim_intro {
            if let Some(path) = ref_file {
                if path.exists() {
                    let (env, _) = Self::compute_rms_envelope(path, Some(ref_start + 5.0))?;
                    let end_idx = (ref_start / WINDOW_SEC).round() as usize;
                    let pat_sec = (ref_start - 1.0).clamp(4.0, 12.0);
                    let pattern_len = (pat_sec / WINDOW_SEC).round() as usize;
                    if end_idx > pattern_len && end_idx <= env.len() {
                        trimmer.ref_jingle_envelope = Some(env[end_idx - pattern_len..end_idx].to_vec());
                    }
                }
            }
        }
        Ok(trimmer)
    }

    fn compute_rms_envelope(path: &Path, max_seconds: Option<f64>) -> Result<(Vec<f32>, f64)> {
        let file = File::open(path)?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp3");

        let probed = symphonia::default::get_probe().format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?;

        let mut format = probed.format;
        let track = format.default_track().context("Aucune piste audio")?;
        let track_id = track.id;
        let sample_rate = track.codec_params.sample_rate.unwrap_or(44100) as usize;
        let channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(2);

        let mut decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())?;

        let samples_per_window = (sample_rate as f64 * WINDOW_SEC) as usize * channels;
        let mut envelope = Vec::new();
        let mut current_sum_sq = 0.0f64;
        let mut current_count = 0usize;
        let mut total_frames = 0usize;

        while let Ok(packet) = format.next_packet() {
            if packet.track_id() != track_id {
                continue;
            }
            if let Ok(decoded) = decoder.decode(&packet) {
                let spec = *decoded.spec();
                let mut sample_buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                sample_buf.copy_interleaved_ref(decoded);

                for &sample in sample_buf.samples() {
                    current_sum_sq += (sample as f64) * (sample as f64);
                    current_count += 1;

                    if current_count >= samples_per_window {
                        let rms = (current_sum_sq / current_count as f64).sqrt() as f32;
                        envelope.push(rms);
                        current_sum_sq = 0.0;
                        current_count = 0;
                    }
                }

                total_frames += sample_buf.samples().len() / channels;
                if let Some(max_s) = max_seconds {
                    if (total_frames as f64 / sample_rate as f64) >= max_s {
                        break;
                    }
                }
            }
        }

        let total_duration = total_frames as f64 / sample_rate as f64;
        Ok((envelope, total_duration))
    }

    fn detect_story_start(&self, env: &[f32]) -> f64 {
        if !self.trim_intro {
            return 0.0;
        }
        let max_idx = ((MAX_SCAN_INTRO_SEC / WINDOW_SEC) as usize).min(env.len());
        if max_idx < (8.0 / WINDOW_SEC) as usize {
            return 0.0;
        }

        if let Some(ref pattern) = self.ref_jingle_envelope {
            let pat_len = pattern.len();
            let min_search_idx = 0usize;
            let mut best_score = -1.0f32;
            let mut best_end_idx = 0usize;

            let pat_mean: f32 = pattern.iter().sum::<f32>() / pat_len as f32;
            let pat_norm: f32 = pattern.iter().map(|v| (v - pat_mean).powi(2)).sum::<f32>().sqrt();

            if pat_norm > 1e-6 {
                for start in min_search_idx..max_idx.saturating_sub(pat_len) {
                    let slice = &env[start..start + pat_len];
                    let sl_mean: f32 = slice.iter().sum::<f32>() / pat_len as f32;
                    let sl_norm: f32 = slice.iter().map(|v| (v - sl_mean).powi(2)).sum::<f32>().sqrt();

                    if sl_norm > 1e-6 {
                        let cov: f32 = pattern
                            .iter()
                            .zip(slice.iter())
                            .map(|(a, b)| (a - pat_mean) * (b - sl_mean))
                            .sum();
                        let corr = cov / (pat_norm * sl_norm);
                        if corr > best_score {
                            best_score = corr;
                            best_end_idx = start + pat_len;
                        }
                    }
                }
            }

            if best_score > 0.65 {
                let approx_sec = best_end_idx as f64 * WINDOW_SEC;
                return self.snap_to_silence_end(env, approx_sec);
            }
        }

        let silence_threshold = 0.012;
        let min_silence_windows = (0.55 / WINDOW_SEC) as usize;
        let start_scan = (18.0 / WINDOW_SEC) as usize;
        let end_scan = ((80.0 / WINDOW_SEC) as usize).min(max_idx);

        let mut silence_intervals: Vec<(usize, usize)> = Vec::new();
        let mut i = start_scan;
        while i < end_scan {
            if env[i] < silence_threshold {
                let s_start = i;
                while i < end_scan && env[i] < silence_threshold {
                    i += 1;
                }
                let s_end = i;
                if s_end - s_start >= min_silence_windows {
                    silence_intervals.push((s_start, s_end));
                }
            } else {
                i += 1;
            }
        }

        for &(s_start, s_end) in &silence_intervals {
            let lookback = (18.0 / WINDOW_SEC) as usize;
            if s_start > lookback {
                let block = &env[s_start - lookback..s_start];
                let avg_rms: f32 = block.iter().sum::<f32>() / block.len() as f32;
                let active_ratio = block.iter().filter(|&&v| v > silence_threshold * 1.5).count() as f32
                    / block.len() as f32;

                let lookahead = ((6.0 / WINDOW_SEC) as usize).min(max_idx.saturating_sub(s_end));
                if lookahead > 20 {
                    let after_block = &env[s_end..s_end + lookahead];
                    let after_active_ratio = after_block
                        .iter()
                        .filter(|&&v| v > silence_threshold * 1.5)
                        .count() as f32
                        / after_block.len() as f32;

                    if avg_rms > 0.04 && active_ratio > 0.82 && after_active_ratio < 0.78 {
                        let cut_idx = s_end.saturating_sub(3);
                        return cut_idx as f64 * WINDOW_SEC;
                    }
                }
            }
        }

        if let Some(&(_, s_end)) = silence_intervals
            .iter()
            .find(|&&(s, _)| (s as f64 * WINDOW_SEC) >= 42.0 && (s as f64 * WINDOW_SEC) <= 68.0)
        {
            return s_end.saturating_sub(3) as f64 * WINDOW_SEC;
        }

        0.0
    }

    fn snap_to_silence_end(&self, env: &[f32], approx_sec: f64) -> f64 {
        let center_idx = (approx_sec / WINDOW_SEC).round() as usize;
        let radius = (3.5 / WINDOW_SEC) as usize;
        let start = center_idx.saturating_sub(radius);
        let end = (center_idx + radius).min(env.len());

        let silence_threshold = 0.014;
        let mut best_cut = center_idx;
        for i in start..end.saturating_sub(4) {
            if env[i] < silence_threshold && env[i + 1] < silence_threshold && env[i + 2] >= silence_threshold {
                best_cut = i;
            }
        }
        best_cut as f64 * WINDOW_SEC
    }

    fn detect_story_end(&self, env: &[f32], total_duration: f64) -> Option<f64> {
        if !self.trim_outro || total_duration < (self.outro_sec + 45.0).max(90.0) {
            return None;
        }

        let search_start_sec = (total_duration - (self.outro_sec + 15.0)).max(30.0);
        let search_end_sec = (total_duration - (self.outro_sec - 15.0).max(5.0)).min(total_duration - 3.0);
        if search_end_sec <= search_start_sec {
            return None;
        }
        let start_idx = (search_start_sec / WINDOW_SEC) as usize;
        let end_idx = ((search_end_sec / WINDOW_SEC) as usize).min(env.len());

        let silence_threshold = 0.010;
        let min_silence_windows = (1.0 / WINDOW_SEC) as usize;

        let mut i = start_idx;
        while i < end_idx {
            if env[i] < silence_threshold {
                let s_start = i;
                while i < end_idx && env[i] < silence_threshold {
                    i += 1;
                }
                let s_end = i;
                if s_end - s_start >= min_silence_windows {
                    let cut_idx = s_start + (s_end - s_start) / 2;
                    return Some(cut_idx as f64 * WINDOW_SEC);
                }
            } else {
                i += 1;
            }
        }
        None
    }

    fn trim_and_boost_mp3(
        &self,
        path: &Path,
        out_cache_path: &Path,
        tx: &Sender<WorkerEvent>,
    ) -> Result<Vec<u8>> {
        let (start_sec, end_sec_opt) = if !self.trim_intro && !self.trim_outro {
            let _ = tx.send(WorkerEvent::Log(format!(
                "🔊 {} -> Audio intégral | Boost +{:.1}dB",
                path.file_name().unwrap_or_default().to_string_lossy(),
                self.boost_db
            )));
            (0.0, None)
        } else {
            let (env, total_dur) = Self::compute_rms_envelope(path, None)?;
            let mut s = self.detect_story_start(&env);
            let mut e = self.detect_story_end(&env, total_dur).unwrap_or(total_dur);

            if e <= s + 5.0 {
                s = 0.0;
                e = total_dur;
            }

            let _ = tx.send(WorkerEvent::Log(format!(
                "✂️🔊 {} -> Début {:05.2}s | Fin {:05.2}s | Boost +{:.1}dB",
                path.file_name().unwrap_or_default().to_string_lossy(),
                s,
                e,
                self.boost_db
            )));
            (s, Some(e))
        };

        if self.has_ffmpeg {
            let tmp_out = out_cache_path.with_extension("tmp.mp3");
            let _ = fs::remove_file(&tmp_out);

            let filter = format!(
                "dynaudnorm=f=150:g=13:p=0.95:m=12.0,volume={}dB,alimiter=limit=0.98:attack=5:release=50",
                self.boost_db
            );

            let mut cmd = Command::new(get_ffmpeg_bin());
            configure_background_cmd(&mut cmd);

            cmd.args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error"]);
            if let Some(end_sec) = end_sec_opt {
                cmd.args([
                    "-ss",
                    &format!("{:.2}", start_sec),
                    "-to",
                    &format!("{:.2}", end_sec),
                ]);
            }
            let status = cmd
                .arg("-i")
                .arg(path)
                .args([
                    "-vn",
                    "-ac",
                    "1",
                    "-ar",
                    "44100",
                    "-af",
                    &filter,
                    "-c:a",
                    "libmp3lame",
                    "-b:a",
                    "128k",
                    "-id3v2_version",
                    "3",
                    "-write_xing",
                    "1",
                ])
                .arg(&tmp_out)
                .status()?;

            if status.success() && is_valid_mp3_file(&tmp_out, 2048) {
                fs::rename(&tmp_out, out_cache_path)?;
                return Ok(fs::read(out_cache_path)?);
            } else {
                let _ = fs::remove_file(&tmp_out);
                let _ = tx.send(WorkerEvent::Log(
                    "⚠️ FFmpeg a échoué sur ce fichier, utilisation de la copie directe...".into(),
                ));
            }
        }

        let raw_file = fs::read(path)?;
        fs::write(out_cache_path, &raw_file)?;
        Ok(raw_file)
    }
}

// ============================================================================
// 3. Générateur de Pack STUdio (.zip) + Synthèse Vocale Multi-Voix
// ============================================================================

#[derive(Clone)]
enum TreeItem {
    Directory {
        clean_name: String,
        path: PathBuf,
        children: Vec<TreeItem>,
    },
    StoryFile {
        clean_name: String,
        audio_path: PathBuf,
    },
}

struct PackBuilder {
    stage_nodes: Vec<StageNode>,
    action_nodes: Vec<ActionNode>,
    assets: Vec<AssetEntry>,
    cache_dir: PathBuf,
    engine_dir: PathBuf,
    voice: TtsVoice,
    edge_tts_checked: bool,
    prefix_regex: Regex,
    trimmer: WaveformTrimmer,
    http_client: Client,
    ai_folder_images: bool,
    ai_story_images: bool,
    use_gemini_images: bool,
    gemini_api_key: String,
    gemini_image_model: String,
    gemini_image_disabled: bool,
    pollinations_consecutive_errors: usize,
    fallback_cover_rgb: Option<RgbImage>,
    tx: Sender<WorkerEvent>,
    processed_items: usize,
    total_items: usize,
}

fn ensure_edge_tts_installed(engine_dir: &Path, tx: &Sender<WorkerEvent>) {
    let py = get_venv_python(engine_dir);
    let mut check_cmd = Command::new(&py);
    configure_background_cmd(&mut check_cmd);
    let ok = check_cmd
        .args(["-c", "import edge_tts"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !ok {
        let _ = tx.send(WorkerEvent::Log(
            "🎙️ Installation automatique des voix neuronales Microsoft (edge-tts)...".into(),
        ));
        let mut install_cmd = Command::new(&py);
        configure_background_cmd(&mut install_cmd);
        let _ = install_cmd
            .args(["-m", "pip", "install", "--prefer-binary", "edge-tts"])
            .status();
    }
}

fn synthesize_raw_tts_to_file(
    text: &str,
    voice: TtsVoice,
    engine_dir: &Path,
    http_client: &Client,
    out_raw_mp3: &Path,
) -> Result<()> {
    if let Some(edge_voice) = voice.edge_voice_id() {
        let py = get_venv_python(engine_dir);
        let mut cmd = Command::new(&py);
        configure_background_cmd(&mut cmd);
        let status = cmd
            .args(["-m", "edge_tts", "--voice", edge_voice, "--text", text, "--write-media"])
            .arg(out_raw_mp3)
            .status();

        if status.map(|s| s.success()).unwrap_or(false) && is_valid_mp3_file(out_raw_mp3, 256) {
            return Ok(());
        }
    }

    let encoded = urlencoding::encode(text);
    let url = format!(
        "https://translate.googleapis.com/translate_tts?ie=UTF-8&q={}&tl=fr&client=tw-ob",
        encoded
    );
    let resp = http_client.get(&url).send()?;
    if !resp.status().is_success() {
        anyhow::bail!("Google TTS a répondu HTTP {}", resp.status());
    }
    let bytes = resp.bytes()?;
    fs::write(out_raw_mp3, &bytes)?;
    if !is_valid_mp3_file(out_raw_mp3, 128) {
        let _ = fs::remove_file(out_raw_mp3);
        anyhow::bail!("Réponse Google TTS invalide (fichier non MP3)");
    }
    Ok(())
}

impl PackBuilder {
    fn new(
        cache_dir: PathBuf,
        engine_dir: PathBuf,
        voice: TtsVoice,
        trimmer: WaveformTrimmer,
        ai_folder_images: bool,
        ai_story_images: bool,
        use_gemini_images: bool,
        gemini_api_key: String,
        gemini_image_model: String,
        tx: Sender<WorkerEvent>,
    ) -> Result<Self> {
        fs::create_dir_all(&cache_dir)?;
        let http_client = Client::builder()
            .timeout(Duration::from_secs(90))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
            .build()?;

        Ok(Self {
            stage_nodes: Vec::new(),
            action_nodes: Vec::new(),
            assets: Vec::new(),
            cache_dir,
            engine_dir,
            voice,
            edge_tts_checked: false,
            prefix_regex: Regex::new(r"^(\d+[\s\-_\.]+)+").unwrap(),
            trimmer,
            http_client,
            ai_folder_images,
            ai_story_images,
            use_gemini_images,
            gemini_api_key,
            gemini_image_model,
            gemini_image_disabled: false,
            pollinations_consecutive_errors: 0,
            fallback_cover_rgb: None,
            tx,
            processed_items: 0,
            total_items: 1,
        })
    }

    fn clean_title(&self, raw_name: &str) -> String {
        let re_already_part = Regex::new(r"(?i)^(?:\d+[\s\-_\.]+)*(partie\s+\d+)$").unwrap();
        if let Some(caps) = re_already_part.captures(raw_name.trim()) {
            return to_title_case(caps.get(1).unwrap().as_str());
        }
        let (_, clean_base, part_opt) = clean_story_title_and_part(raw_name);
        if let Some(p) = part_opt {
            if clean_base.to_lowercase().starts_with("partie") {
                return format!("Partie {}", p);
            }
        }
        let without_prefix = self.prefix_regex.replace(&clean_base, "");
        without_prefix.replace('_', " ").trim().to_string()
    }

    fn count_tree_items(items: &[TreeItem]) -> usize {
        let mut count = 0;
        for item in items {
            count += 1;
            if let TreeItem::Directory { children, .. } = item {
                count += Self::count_tree_items(children);
            }
        }
        count
    }

    fn scan_dir(&self, dir: &Path) -> Result<Vec<TreeItem>> {
        let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());

        let mut items = Vec::new();
        for entry in entries {
            let path = entry.path();
            let file_name = path.file_name().unwrap().to_string_lossy().to_string();
            if file_name.starts_with('.') {
                continue;
            }

            if path.is_dir() {
                let children = self.scan_dir(&path)?;
                if !children.is_empty() {
                    items.push(TreeItem::Directory {
                        clean_name: self.clean_title(&file_name),
                        path,
                        children,
                    });
                }
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if ext.eq_ignore_ascii_case("mp3") {
                    let stem = path.file_stem().unwrap().to_string_lossy().to_string();
                    items.push(TreeItem::StoryFile {
                        clean_name: self.clean_title(&stem),
                        audio_path: path,
                    });
                }
            }
        }
        Ok(items)
    }

    fn get_or_create_tts(&mut self, text: &str) -> Result<String> {
        if !self.edge_tts_checked && self.voice.edge_voice_id().is_some() {
            ensure_edge_tts_installed(&self.engine_dir, &self.tx);
            self.edge_tts_checked = true;
        }

        let safe_text = if text.trim().is_empty() { "Histoire" } else { text.trim() };
        let mut hasher = Sha256::new();
        hasher.update(
            format!(
                "v3_{}_{}_{:.1}",
                self.voice.cache_key(),
                safe_text,
                self.trimmer.boost_db
            )
            .as_bytes(),
        );
        let hash = format!("{:x}", hasher.finalize());
        let cached_mp3 = self.cache_dir.join(format!("tts_{}.mp3", &hash[..16]));

        let mp3_bytes = if is_valid_mp3_file(&cached_mp3, 512) {
            fs::read(&cached_mp3)?
        } else {
            let _ = fs::remove_file(&cached_mp3);
            let _ = self.tx.send(WorkerEvent::Log(format!(
                "🎙️ Voix ({}) : \"{}\"",
                self.voice.cache_key(),
                safe_text
            )));

            let raw_tmp = self.cache_dir.join(format!("tmp_tts_in_{}.mp3", &hash[..8]));
            let out_tmp = self.cache_dir.join(format!("tmp_tts_out_{}.mp3", &hash[..8]));
            let _ = fs::remove_file(&raw_tmp);
            let _ = fs::remove_file(&out_tmp);

            synthesize_raw_tts_to_file(
                safe_text,
                self.voice,
                &self.engine_dir,
                &self.http_client,
                &raw_tmp,
            )?;

            if self.trimmer.has_ffmpeg {
                let filter = format!(
                    "dynaudnorm=f=100:g=7:p=0.95,volume={}dB,alimiter=limit=0.98",
                    self.trimmer.boost_db
                );

                let mut cmd = Command::new(get_ffmpeg_bin());
                configure_background_cmd(&mut cmd);

                let status = cmd
                    .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
                    .arg(&raw_tmp)
                    .args([
                        "-vn",
                        "-ac",
                        "1",
                        "-ar",
                        "44100",
                        "-af",
                        &filter,
                        "-c:a",
                        "libmp3lame",
                        "-b:a",
                        "128k",
                        "-id3v2_version",
                        "3",
                        "-write_xing",
                        "1",
                    ])
                    .arg(&out_tmp)
                    .status();

                if status.map(|s| s.success()).unwrap_or(false) && is_valid_mp3_file(&out_tmp, 512) {
                    fs::rename(&out_tmp, &cached_mp3)?;
                } else {
                    let _ = fs::remove_file(&out_tmp);
                    fs::rename(&raw_tmp, &cached_mp3)?;
                }
                let _ = fs::remove_file(&raw_tmp);
            } else {
                fs::rename(&raw_tmp, &cached_mp3)?;
            }

            fs::read(&cached_mp3)?
        };

        let asset_name = format!("{}.mp3", Uuid::new_v4());
        self.assets.push(AssetEntry {
            zip_filename: asset_name.clone(),
            data: mp3_bytes,
        });
        Ok(asset_name)
    }

    fn get_or_create_image(
        &mut self,
        title: &str,
        custom_img_path: Option<PathBuf>,
        use_ai_illustration: bool,
        is_folder: bool,
    ) -> Result<String> {
        let asset_name = format!("{}.png", Uuid::new_v4());

        if let Some(img_path) = custom_img_path {
            if img_path.exists() {
                let img = image::open(&img_path)?;
                let resized = img.resize_exact(320, 240, image::imageops::FilterType::Lanczos3);
                let mut buf = Cursor::new(Vec::new());
                resized.write_to(&mut buf, image::ImageFormat::Png)?;
                self.assets.push(AssetEntry {
                    zip_filename: asset_name.clone(),
                    data: buf.into_inner(),
                });
                return Ok(asset_name);
            }
        }

        let provider_sig = if use_ai_illustration && self.use_gemini_images && !self.gemini_api_key.trim().is_empty() {
            format!("gemini:{}", self.gemini_image_model)
        } else if use_ai_illustration {
            "pollinations".to_string()
        } else {
            "none".to_string()
        };

        let mut hasher = Sha256::new();
        hasher.update(
            format!(
                "img_v4_{}_{}_{}_{}",
                provider_sig, title, use_ai_illustration, is_folder
            )
            .as_bytes(),
        );
        let hash = format!("{:x}", hasher.finalize());
        let cached_png = self.cache_dir.join(format!("img_theme_{}.png", &hash[..16]));

        if cached_png.exists() && fs::metadata(&cached_png).map(|m| m.len() > 256).unwrap_or(false) {
            let data = fs::read(&cached_png)?;
            self.assets.push(AssetEntry {
                zip_filename: asset_name.clone(),
                data,
            });
            return Ok(asset_name);
        }

        let mut base_img = self
            .fallback_cover_rgb
            .clone()
            .unwrap_or_else(|| RgbImage::from_pixel(320, 240, Rgb([18, 24, 42])));
        let mut ai_succeeded = !use_ai_illustration;

        if use_ai_illustration {
            let prompt = format!(
                "children fairytale storybook illustration of {}, cute colorful digital painting, vibrant magical lighting, centered subject, no text, no letters",
                title
            );

            if self.use_gemini_images
                && !self.gemini_image_disabled
                && !self.gemini_api_key.trim().is_empty()
            {
                let _ = self
                    .tx
                    .send(WorkerEvent::Log(format!("🎨 Illustration Gemini : \"{}\"...", title)));
                match gemini::generate_image(
                    &self.http_client,
                    &self.gemini_api_key,
                    &self.gemini_image_model,
                    &prompt,
                    "4:3",
                ) {
                    Ok(bytes) => {
                        if let Ok(decoded_img) = image::load_from_memory(&bytes) {
                            let resized = decoded_img
                                .resize_exact(320, 240, image::imageops::FilterType::Lanczos3);
                            base_img = resized.to_rgb8();
                            ai_succeeded = true;
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("limit: 0")
                            || msg.contains("Free Tier")
                            || (msg.contains("429") && msg.to_lowercase().contains("quota"))
                        {
                            self.gemini_image_disabled = true;
                            let _ = self.tx.send(WorkerEvent::Log(
                                "ℹ️ Gemini Image indisponible sur votre forfait (limit: 0 / Free Tier) — désactivé pour le reste du pack.".into(),
                            ));
                        } else {
                            let _ = self.tx.send(WorkerEvent::Log(format!(
                                "⚠️ Gemini image indisponible pour \"{}\" ({}) — fallback Pollinations...",
                                title, e
                            )));
                        }
                    }
                }
            }

            if !ai_succeeded && self.pollinations_consecutive_errors < 2 {
                let _ = self
                    .tx
                    .send(WorkerEvent::Log(format!("🎨 Illustration IA (Pollinations) : \"{}\"...", title)));
                let encoded_prompt = urlencoding::encode(&prompt);
                let url = format!(
                    "https://image.pollinations.ai/prompt/{}?width=320&height=240&nologo=true&seed=42",
                    encoded_prompt
                );

                let mut pol_ok = false;
                if let Ok(resp) = self.http_client.get(&url).send() {
                    if resp.status().is_success() {
                        if let Ok(bytes) = resp.bytes() {
                            if let Ok(decoded_img) = image::load_from_memory(&bytes) {
                                let resized = decoded_img
                                    .resize_exact(320, 240, image::imageops::FilterType::Lanczos3);
                                base_img = resized.to_rgb8();
                                ai_succeeded = true;
                                pol_ok = true;
                            }
                        }
                    }
                }

                if pol_ok {
                    self.pollinations_consecutive_errors = 0;
                } else {
                    self.pollinations_consecutive_errors += 1;
                    if self.pollinations_consecutive_errors >= 2 {
                        let _ = self.tx.send(WorkerEvent::Log(
                            "ℹ️ Pollinations indisponible — bascule sur la jaquette locale du pack.".into(),
                        ));
                    }
                }
            }

            if !ai_succeeded && self.fallback_cover_rgb.is_none() {
                let _ = self.tx.send(WorkerEvent::Log(format!(
                    "⚠️ Illustration IA indisponible pour \"{}\" (fond uni utilisé, non mis en cache)",
                    title
                )));
            }
        }

        let has_ai_bg = (use_ai_illustration && ai_succeeded) || self.fallback_cover_rgb.is_some();
        let banner_top = if has_ai_bg { 166 } else { 0 };
        let border_color = if is_folder {
            Rgb([255, 205, 60])
        } else {
            Rgb([90, 190, 255])
        };

        if has_ai_bg {
            for x in 0..320 {
                base_img.put_pixel(x, banner_top, border_color);
                base_img.put_pixel(x, banner_top + 1, border_color);
            }
            for y in (banner_top + 2)..240 {
                for x in 0..320 {
                    let p = base_img.get_pixel(x, y);
                    let r = ((p[0] as u32 * 22) / 100 + 8) as u8;
                    let g = ((p[1] as u32 * 22) / 100 + 10) as u8;
                    let b = ((p[2] as u32 * 22) / 100 + 20) as u8;
                    base_img.put_pixel(x, y, Rgb([r, g, b]));
                }
            }
        }

        let font_paths = [
            "C:\\Windows\\Fonts\\arialbd.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];

        if let Some(font_data) = font_paths.iter().find_map(|p| fs::read(p).ok()) {
            if let Ok(font) = FontRef::try_from_slice(&font_data) {
                let scale = if has_ai_bg {
                    PxScale::from(21.0)
                } else {
                    PxScale::from(28.0)
                };
                let max_chars = if has_ai_bg { 24 } else { 19 };

                let words: Vec<&str> = title.split_whitespace().collect();
                let mut lines = Vec::new();
                let mut current_line = String::new();

                for word in words {
                    if current_line.len() + word.len() + 1 > max_chars && !current_line.is_empty() {
                        lines.push(current_line);
                        current_line = word.to_string();
                    } else {
                        if !current_line.is_empty() {
                            current_line.push(' ');
                        }
                        current_line.push_str(word);
                    }
                }
                if !current_line.is_empty() {
                    lines.push(current_line);
                }

                if has_ai_bg {
                    let max_lines = lines.len().min(2);
                    let line_height = 24i32;
                    let start_y = 204i32.saturating_sub((max_lines as i32 * line_height) / 2);
                    for (i, line) in lines.iter().take(2).enumerate() {
                        draw_text_mut(
                            &mut base_img,
                            border_color,
                            14,
                            start_y + (i as i32 * line_height),
                            scale,
                            &font,
                            line,
                        );
                    }
                } else {
                    let max_lines = lines.len().min(4);
                    let start_y = 120i32.saturating_sub((max_lines as i32 * 34) / 2);
                    for (i, line) in lines.iter().take(4).enumerate() {
                        draw_text_mut(
                            &mut base_img,
                            border_color,
                            20,
                            start_y + (i as i32 * 34),
                            scale,
                            &font,
                            line,
                        );
                    }
                }
            }
        }

        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(base_img).write_to(&mut buf, image::ImageFormat::Png)?;
        let png_bytes = buf.into_inner();
        if ai_succeeded {
            fs::write(&cached_png, &png_bytes)?;
        }

        self.assets.push(AssetEntry {
            zip_filename: asset_name.clone(),
            data: png_bytes,
        });
        Ok(asset_name)
    }

    fn add_trimmed_story_audio(&mut self, path: &Path) -> Result<String> {
        let meta_len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let key = format!(
            "{}_{}_{}",
            self.trimmer.cache_signature,
            path.to_string_lossy(),
            meta_len
        );
        let mut hasher = Sha256::new();
        hasher.update(key.as_bytes());
        let hash = format!("{:x}", hasher.finalize());
        let cached_trimmed = self.cache_dir.join(format!("trimmed_boost_{}.mp3", &hash[..16]));

        let data = if is_valid_mp3_file(&cached_trimmed, 2048) {
            let _ = self.tx.send(WorkerEvent::Log(format!(
                "⚡ En cache valide : {}",
                path.file_name().unwrap().to_string_lossy()
            )));
            fs::read(&cached_trimmed)?
        } else {
            let _ = fs::remove_file(&cached_trimmed);
            self.trimmer.trim_and_boost_mp3(path, &cached_trimmed, &self.tx)?
        };

        let asset_name = format!("{}.mp3", Uuid::new_v4());
        self.assets.push(AssetEntry {
            zip_filename: asset_name.clone(),
            data,
        });
        Ok(asset_name)
    }

    fn build_menu_level(
        &mut self,
        menu_name: &str,
        items: &[TreeItem],
        parent_action_id: Option<String>,
        parent_option_index: usize,
    ) -> Result<String> {
        let menu_action_id = Uuid::new_v4().to_string();
        let option_stage_uuids: Vec<String> = items.iter().map(|_| Uuid::new_v4().to_string()).collect();

        let is_multipart_folder = items.len() > 1
            && items.iter().all(|item| match item {
                TreeItem::StoryFile { clean_name, .. } => clean_name.to_lowercase().starts_with("partie "),
                _ => false,
            });

        let play_action_ids: Vec<String> = items.iter().map(|_| Uuid::new_v4().to_string()).collect();

        self.action_nodes.push(ActionNode {
            id: menu_action_id.clone(),
            name: format!("Menu: {}", menu_name),
            position: Position { x: 0, y: 0 },
            options: option_stage_uuids.clone(),
        });

        let home_transition = parent_action_id.clone().map(|act_id| Transition {
            action_node: act_id,
            option_index: parent_option_index,
        });

        for (idx, item) in items.iter().enumerate() {
            self.processed_items += 1;
            let progress = (self.processed_items as f32 / self.total_items.max(1) as f32).min(0.98);
            let item_stage_uuid = option_stage_uuids[idx].clone();

            match item {
                TreeItem::Directory {
                    clean_name,
                    path,
                    children,
                } => {
                    let _ = self.tx.send(WorkerEvent::Progress(
                        progress,
                        format!("Dossier : {}", clean_name),
                    ));
                    let tts_asset = self.get_or_create_tts(clean_name)?;
                    let img_asset = self.get_or_create_image(
                        clean_name,
                        Some(path.join("cover.png")),
                        self.ai_folder_images,
                        true,
                    )?;
                    let child_action_id = self.build_menu_level(
                        clean_name,
                        children,
                        Some(menu_action_id.clone()),
                        idx,
                    )?;

                    self.stage_nodes.push(StageNode {
                        uuid: item_stage_uuid,
                        node_type: "stage".to_string(),
                        name: format!("Dossier: {}", clean_name),
                        position: Position { x: 0, y: 0 },
                        image: Some(img_asset),
                        audio: Some(tts_asset),
                        ok_transition: Some(Transition {
                            action_node: child_action_id,
                            option_index: 0,
                        }),
                        home_transition: home_transition.clone(),
                        control_settings: ControlSettings {
                            wheel: true,
                            ok: true,
                            home: true,
                            pause: false,
                            autoplay: false,
                        },
                        square_one: false,
                    });
                }

                TreeItem::StoryFile {
                    clean_name,
                    audio_path,
                } => {
                    let screen_title = clean_name.clone();
                    let _ = self.tx.send(WorkerEvent::Progress(
                        progress,
                        format!("Histoire : {}", screen_title),
                    ));

                    let tts_asset = self.get_or_create_tts(&screen_title)?;
                    let img_asset = self.get_or_create_image(
                        &screen_title,
                        Some(audio_path.with_extension("png")),
                        self.ai_story_images && !is_multipart_folder,
                        false,
                    )?;
                    let story_audio_asset = self.add_trimmed_story_audio(audio_path)?;

                    let play_stage_uuid = Uuid::new_v4().to_string();
                    let play_action_id = play_action_ids[idx].clone();

                    self.action_nodes.push(ActionNode {
                        id: play_action_id.clone(),
                        name: format!("Play: {}", screen_title),
                        position: Position { x: 0, y: 0 },
                        options: vec![play_stage_uuid.clone()],
                    });

                    let end_of_story_transition = if is_multipart_folder && idx + 1 < items.len() {
                        Transition {
                            action_node: play_action_ids[idx + 1].clone(),
                            option_index: 0,
                        }
                    } else {
                        let next_idx = (idx + 1) % items.len();
                        Transition {
                            action_node: menu_action_id.clone(),
                            option_index: next_idx,
                        }
                    };

                    let manual_home_transition = Transition {
                        action_node: menu_action_id.clone(),
                        option_index: idx,
                    };

                    self.stage_nodes.push(StageNode {
                        uuid: item_stage_uuid,
                        node_type: "stage".to_string(),
                        name: format!("Choix: {}", screen_title),
                        position: Position { x: 0, y: 0 },
                        image: Some(img_asset),
                        audio: Some(tts_asset),
                        ok_transition: Some(Transition {
                            action_node: play_action_id,
                            option_index: 0,
                        }),
                        home_transition: home_transition.clone(),
                        control_settings: ControlSettings {
                            wheel: true,
                            ok: true,
                            home: true,
                            pause: false,
                            autoplay: false,
                        },
                        square_one: false,
                    });

                    self.stage_nodes.push(StageNode {
                        uuid: play_stage_uuid,
                        node_type: "stage".to_string(),
                        name: format!("Histoire: {}", screen_title),
                        position: Position { x: 0, y: 0 },
                        image: None,
                        audio: Some(story_audio_asset),
                        ok_transition: Some(end_of_story_transition),
                        home_transition: Some(manual_home_transition),
                        control_settings: ControlSettings {
                            wheel: false,
                            ok: false,
                            home: true,
                            pause: true,
                            autoplay: true,
                        },
                        square_one: false,
                    });
                }
            }
        }
        Ok(menu_action_id)
    }
}

fn build_flam_thumbnail_png(source_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(source_bytes)?;
    let thumb = img.resize(240, 240, image::imageops::FilterType::Lanczos3);
    let mut buf = Cursor::new(Vec::new());
    thumb.write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

fn load_local_cover_image(dir: &Path) -> Option<image::DynamicImage> {
    for candidate in ["cover.jpg", "cover.png", "cover.jpeg", "folder.jpg", "folder.png"] {
        let p = dir.join(candidate);
        if p.is_file() {
            if let Ok(bytes) = fs::read(&p) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    return Some(img);
                }
            }
        }
    }
    None
}

fn load_asset_image(builder: &PackBuilder, asset_name: &str) -> image::DynamicImage {
    builder
        .assets
        .iter()
        .find(|a| a.zip_filename == asset_name)
        .and_then(|a| image::load_from_memory(&a.data).ok())
        .unwrap_or_else(|| image::DynamicImage::ImageRgb8(RgbImage::from_pixel(320, 212, Rgb([22, 34, 62]))))
}

fn load_asset_bytes(builder: &PackBuilder, asset_name: &str) -> Vec<u8> {
    builder
        .assets
        .iter()
        .find(|a| a.zip_filename == asset_name)
        .map(|a| a.data.clone())
        .unwrap_or_default()
}

fn collect_flam_mp3_stories(
    builder: &mut PackBuilder,
    items: &[TreeItem],
    out_stories: &mut Vec<flam_native::FlamMp3Story>,
    cache_dir: &Path,
    ffmpeg_bin: &Path,
    has_ffmpeg: bool,
    tx: &Sender<WorkerEvent>,
) -> Result<()> {
    for item in items {
        match item {
            TreeItem::Directory {
                clean_name,
                path,
                children,
            } => {
                let mut direct_eps = Vec::new();
                let mut sub_dirs = Vec::new();
                for ch in children {
                    match ch {
                        TreeItem::StoryFile {
                            clean_name: ep_name,
                            audio_path,
                        } => {
                            builder.processed_items += 1;
                            let progress =
                                0.08 + 0.85 * (builder.processed_items as f32 / builder.total_items.max(1) as f32);
                            let _ = tx.send(WorkerEvent::Progress(
                                progress,
                                format!("FLAM audio : {}", ep_name),
                            ));
                            let raw_asset = builder.add_trimmed_story_audio(audio_path)?;
                            let raw_bytes = load_asset_bytes(builder, &raw_asset);
                            let stereo_bytes = if has_ffmpeg {
                                let mut h = Sha256::new();
                                h.update(audio_path.to_string_lossy().as_bytes());
                                h.update((raw_bytes.len() as u64).to_le_bytes());
                                let key = format!("{:x}", h.finalize());
                                flam_native::transcode_mp3_for_flam_stereo(
                                    ffmpeg_bin,
                                    &raw_bytes,
                                    cache_dir,
                                    &key[..20],
                                )
                                .unwrap_or(raw_bytes)
                            } else {
                                raw_bytes
                            };
                            direct_eps.push(flam_native::FlamMp3Episode {
                                title: ep_name.clone(),
                                mp3_bytes: stereo_bytes,
                            });
                        }
                        TreeItem::Directory { .. } => sub_dirs.push(ch.clone()),
                    }
                }

                if !direct_eps.is_empty() {
                    let story_img = if let Some(local) = load_local_cover_image(path) {
                        local
                    } else if !builder.ai_folder_images {
                        if let Some(ref fallback_rgb) = builder.fallback_cover_rgb {
                            image::DynamicImage::ImageRgb8(fallback_rgb.clone())
                        } else {
                            let img_asset = builder.get_or_create_image(
                                clean_name,
                                Some(path.join("cover.png")),
                                false,
                                true,
                            )?;
                            load_asset_image(builder, &img_asset)
                        }
                    } else {
                        let img_asset = builder.get_or_create_image(
                            clean_name,
                            Some(path.join("cover.png")),
                            builder.ai_folder_images,
                            true,
                        )?;
                        load_asset_image(builder, &img_asset)
                    };
                    out_stories.push(flam_native::FlamMp3Story {
                        title: clean_name.clone(),
                        image: story_img,
                        episodes: direct_eps,
                    });
                }

                if !sub_dirs.is_empty() {
                    collect_flam_mp3_stories(
                        builder,
                        &sub_dirs,
                        out_stories,
                        cache_dir,
                        ffmpeg_bin,
                        has_ffmpeg,
                        tx,
                    )?;
                }
            }
            TreeItem::StoryFile {
                clean_name,
                audio_path,
            } => {
                builder.processed_items += 1;
                let progress =
                    0.08 + 0.85 * (builder.processed_items as f32 / builder.total_items.max(1) as f32);
                let _ = tx.send(WorkerEvent::Progress(
                    progress,
                    format!("FLAM audio : {}", clean_name),
                ));
                let raw_asset = builder.add_trimmed_story_audio(audio_path)?;
                let raw_bytes = load_asset_bytes(builder, &raw_asset);
                let stereo_bytes = if has_ffmpeg {
                    let mut h = Sha256::new();
                    h.update(audio_path.to_string_lossy().as_bytes());
                    h.update((raw_bytes.len() as u64).to_le_bytes());
                    let key = format!("{:x}", h.finalize());
                    flam_native::transcode_mp3_for_flam_stereo(
                        ffmpeg_bin,
                        &raw_bytes,
                        cache_dir,
                        &key[..20],
                    )
                    .unwrap_or(raw_bytes)
                } else {
                    raw_bytes
                };
                let story_img = if let Some(parent) = audio_path.parent() {
                    if let Some(local) = load_local_cover_image(parent) {
                        local
                    } else {
                        let img_asset = builder.get_or_create_image(
                            clean_name,
                            Some(audio_path.with_extension("png")),
                            builder.ai_story_images,
                            false,
                        )?;
                        load_asset_image(builder, &img_asset)
                    }
                } else {
                    image::DynamicImage::ImageRgb8(RgbImage::from_pixel(320, 212, Rgb([22, 34, 62])))
                };
                out_stories.push(flam_native::FlamMp3Story {
                    title: clean_name.clone(),
                    image: story_img,
                    episodes: vec![flam_native::FlamMp3Episode {
                        title: clean_name.clone(),
                        mp3_bytes: stereo_bytes,
                    }],
                });
            }
        }
    }
    Ok(())
}

fn run_pack_build_pipeline(cfg: BuildConfig, engine_dir: PathBuf, tx: Sender<WorkerEvent>) {
    let res: Result<()> = (|| {
        auto_organize_and_clean_filenames(&cfg.input_dir, &tx)?;

        let mut preview = Vec::new();
        build_tree_preview(&cfg.input_dir, 0, &mut preview);
        let _ = tx.send(WorkerEvent::TreePreviewUpdated(preview));

        let fallback_name = cfg
            .input_dir
            .file_name()
            .context("Dossier invalide")?
            .to_string_lossy()
            .to_string();

        let cache_dir = cfg.input_dir.join(".lunii_cache");
        let trimmer = WaveformTrimmer::new(
            cfg.trim_intro,
            cfg.ref_file.as_deref(),
            cfg.ref_start,
            cfg.trim_outro,
            cfg.outro_sec,
            cfg.boost_db,
        )?;

        let mut builder = PackBuilder::new(
            cache_dir.clone(),
            engine_dir.clone(),
            cfg.voice,
            trimmer,
            cfg.ai_folder_images,
            cfg.ai_story_images,
            cfg.use_gemini_images,
            cfg.gemini_api_key.clone(),
            cfg.gemini_image_model.clone(),
            tx.clone(),
        )?;

        // Utilise le titre saisi par l'utilisateur dans le champ dédié (ou à défaut le nom du dossier nettoyé)
        let pack_title = if !cfg.pack_title.trim().is_empty() {
            cfg.pack_title.trim().to_string()
        } else {
            builder.clean_title(&fallback_name)
        };

        let _ = tx.send(WorkerEvent::Log(format!(
            "🏷️ Titre du pack ({}) : \"{}\"",
            cfg.target_format.label(),
            pack_title
        )));

        let tree = builder.scan_dir(&cfg.input_dir)?;
        if tree.is_empty() {
            anyhow::bail!("Aucun fichier MP3 trouvé dans {:?}", cfg.input_dir);
        }

        builder.total_items = PackBuilder::count_tree_items(&tree);

        let local_root_cover = load_local_cover_image(&cfg.input_dir);
        if let Some(ref img) = local_root_cover {
            builder.fallback_cover_rgb = Some(
                img.resize_exact(320, 240, image::imageops::FilterType::Lanczos3)
                    .to_rgb8(),
            );
        }

        if cfg.target_format == TargetFormat::FlamNative {
            let has_ffmpeg = check_ffmpeg_available();
            let ffmpeg_bin = get_ffmpeg_bin();
            let cover_image = if let Some(local) = local_root_cover {
                local
            } else {
                let root_img = builder.get_or_create_image(
                    &pack_title,
                    Some(cfg.input_dir.join("cover.png")),
                    cfg.ai_folder_images,
                    true,
                )?;
                load_asset_image(&builder, &root_img)
            };

            let mut stories = Vec::new();
            collect_flam_mp3_stories(
                &mut builder,
                &tree,
                &mut stories,
                &cache_dir,
                Path::new(&ffmpeg_bin),
                has_ffmpeg,
                &tx,
            )?;

            let exe_dir = get_exe_dir();
            let app_root = get_app_root_dir();
            let mut search_dirs: Vec<&Path> = Vec::new();
            if let Some(parent) = cfg.output_zip.parent() {
                search_dirs.push(parent);
            }
            search_dirs.push(&app_root);
            search_dirs.push(&exe_dir);
            let stable_uuid = resolve_or_create_flam_uuid(
                &cfg.input_dir,
                &cfg.output_zip,
                &pack_title,
                &search_dirs,
                &tx,
            );

            let _ = tx.send(WorkerEvent::Progress(
                0.96,
                "Création du pack natif FLAM couleur (.plain.pk)...".into(),
            ));
            let pack_data = flam_native::FlamMp3PackData {
                uuid: Some(stable_uuid),
                title: pack_title.clone(),
                author: "Lunii Pack Builder".into(),
                cover_image,
                stories,
            };
            let uuid = flam_native::build_flam_mp3_pack(&cfg.output_zip, &pack_data)?;
            let _ = tx.send(WorkerEvent::Log(format!(
                "🔥 Pack natif FLAM \"{}\" créé : {:?} (UUID: {})",
                pack_title, cfg.output_zip, uuid
            )));
            let _ = tx.send(WorkerEvent::PackCreated(cfg.output_zip.clone()));

            if cfg.auto_sync_after_build {
                let _ = tx.send(WorkerEvent::Progress(
                    0.99,
                    "Chiffrement (.lua -> .lsf) et transfert USB sur la FLAM...".into(),
                ));
                run_lunii_qt_bridge_cmd(
                    &engine_dir,
                    &["import", &cfg.output_zip.to_string_lossy()],
                    &tx,
                );
            }
            return Ok(());
        }

        let cover_uuid = Uuid::new_v4().to_string();
        let cover_path = cfg.input_dir.join("cover.png");
        let root_tts = builder.get_or_create_tts(&pack_title)?;
        let root_img = builder.get_or_create_image(
            &pack_title,
            Some(cover_path.clone()),
            cfg.ai_folder_images,
            true,
        )?;
        let thumbnail_png = if cover_path.exists() {
            fs::read(&cover_path)
                .ok()
                .and_then(|b| build_flam_thumbnail_png(&b).ok())
        } else {
            builder
                .assets
                .iter()
                .find(|a| a.zip_filename == root_img)
                .and_then(|a| build_flam_thumbnail_png(&a.data).ok())
        };
        let root_menu_action_id = builder.build_menu_level(&pack_title, &tree, None, 0)?;

        builder.stage_nodes.insert(
            0,
            StageNode {
                uuid: cover_uuid,
                node_type: "cover".to_string(),
                name: pack_title.clone(),
                position: Position { x: 0, y: 0 },
                image: Some(root_img),
                audio: Some(root_tts),
                ok_transition: Some(Transition {
                    action_node: root_menu_action_id,
                    option_index: 0,
                }),
                home_transition: None,
                control_settings: ControlSettings {
                    wheel: true,
                    ok: true,
                    home: false,
                    pause: false,
                    autoplay: false,
                },
                square_one: true,
            },
        );

        let story_pack = StoryPack {
            format: "v1".to_string(),
            title: pack_title.clone(),
            version: 1,
            description: format!("Pack généré et boosté automatiquement ({})", pack_title),
            stage_nodes: builder.stage_nodes,
            action_nodes: builder.action_nodes,
        };

        let _ = tx.send(WorkerEvent::Progress(0.99, "Compression de l'archive .ZIP...".into()));
        let zip_file = File::create(&cfg.output_zip)?;
        let mut zip = ZipWriter::new(zip_file);
        let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let story_json = serde_json::to_string_pretty(&story_pack)?;
        zip.start_file("story.json", options)?;
        zip.write_all(story_json.as_bytes())?;

        if let Some(thumb_bytes) = thumbnail_png {
            zip.start_file("thumbnail.png", options)?;
            zip.write_all(&thumb_bytes)?;
            let _ = tx.send(WorkerEvent::Log(
                "🖼️ Jaquette couleur FLAM (thumbnail.png) ajoutée à l'archive.".into(),
            ));
        }

        for asset in builder.assets {
            zip.start_file(format!("assets/{}", asset.zip_filename), options)?;
            zip.write_all(&asset.data)?;
        }
        zip.finish()?;

        let _ = tx.send(WorkerEvent::Log(format!(
            "✅ Pack \"{}\" créé avec succès : {:?}",
            pack_title, cfg.output_zip
        )));
        let _ = tx.send(WorkerEvent::PackCreated(cfg.output_zip.clone()));

        if cfg.auto_sync_after_build {
            let _ = tx.send(WorkerEvent::Progress(
                0.99,
                "Transfert USB et chiffrement vers la Lunii/FLAM via Lunii.QT...".into(),
            ));
            run_lunii_qt_bridge_cmd(
                &engine_dir,
                &["import", &cfg.output_zip.to_string_lossy()],
                &tx,
            );
        }

        Ok(())
    })();

    if let Err(e) = res {
        let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur : {}", e)));
    }
    let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
    let _ = tx.send(WorkerEvent::Finished);
}

// ============================================================================
// 4. Pipeline Autonome d'Histoires Interactives FLAM (Gemini + Multi-Voix)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InteractiveImageMode {
    Gemini,
    Pollinations,
    TextCard,
}

impl InteractiveImageMode {
    fn label(&self) -> &'static str {
        match self {
            InteractiveImageMode::Gemini => "✨ API Gemini (Haute qualité & cohérent)",
            InteractiveImageMode::Pollinations => "🌐 Pollinations.ai (Gratuit)",
            InteractiveImageMode::TextCard => "📝 Cartes texte stylisées (Rapide / Hors-ligne)",
        }
    }
}

#[derive(Clone)]
struct InteractiveBuildConfig {
    target_format: TargetFormat,
    gemini_cfg: GeminiConfig,
    image_mode: InteractiveImageMode,
    ai_choice_images: bool,
    boost_db: f64,
    output_zip: PathBuf,
    auto_sync_after_build: bool,
}

fn voice_for_profile(profile: &str) -> TtsVoice {
    match profile.to_lowercase().as_str() {
        "child" => TtsVoice::EloiseChild,
        "woman" => TtsVoice::DeniseWarm,
        "man" => TtsVoice::HenriCalm,
        "boy" => TtsVoice::RemyDynamic,
        _ => TtsVoice::VivienneStoryteller,
    }
}

fn check_ffmpeg_available() -> bool {
    let mut ff_check = Command::new(get_ffmpeg_bin());
    configure_background_cmd(&mut ff_check);
    ff_check
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn slugify_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else if c.is_whitespace() || c == '-' || c == '_' {
                '-'
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "histoire".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

fn render_card_image_png(
    base_opt: Option<&RgbImage>,
    label: &str,
    accent: Rgb<u8>,
    banner_only_if_bg: bool,
) -> Result<Vec<u8>> {
    let mut img = if let Some(b) = base_opt {
        b.clone()
    } else {
        RgbImage::from_pixel(320, 240, Rgb([18, 24, 42]))
    };

    let has_bg = base_opt.is_some();
    if has_bg && banner_only_if_bg {
        let banner_top = 172u32;
        for x in 0..320 {
            img.put_pixel(x, banner_top, accent);
            img.put_pixel(x, banner_top + 1, accent);
        }
        for y in (banner_top + 2)..240 {
            for x in 0..320 {
                let p = img.get_pixel(x, y);
                let r = ((p[0] as u32 * 22) / 100 + 8) as u8;
                let g = ((p[1] as u32 * 22) / 100 + 10) as u8;
                let b = ((p[2] as u32 * 22) / 100 + 20) as u8;
                img.put_pixel(x, y, Rgb([r, g, b]));
            }
        }
    } else if has_bg && !banner_only_if_bg {
        // Assombrir légèrement le fond de la scène pour rendre un choix très lisible
        for y in 0..240 {
            for x in 0..320 {
                let p = img.get_pixel(x, y);
                let r = ((p[0] as u32 * 30) / 100 + 6) as u8;
                let g = ((p[1] as u32 * 30) / 100 + 8) as u8;
                let b = ((p[2] as u32 * 30) / 100 + 16) as u8;
                img.put_pixel(x, y, Rgb([r, g, b]));
            }
        }
        for x in 0..320 {
            img.put_pixel(x, 0, accent);
            img.put_pixel(x, 1, accent);
            img.put_pixel(x, 238, accent);
            img.put_pixel(x, 239, accent);
        }
    }

    let font_paths = [
        "C:\\Windows\\Fonts\\arialbd.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];

    if !label.trim().is_empty() {
        if let Some(font_data) = font_paths.iter().find_map(|p| fs::read(p).ok()) {
            if let Ok(font) = FontRef::try_from_slice(&font_data) {
                let compact = has_bg && banner_only_if_bg;
                let scale = if compact {
                    PxScale::from(20.0)
                } else {
                    PxScale::from(25.0)
                };
                let max_chars = if compact { 26 } else { 20 };

                let words: Vec<&str> = label.split_whitespace().collect();
                let mut lines = Vec::new();
                let mut current = String::new();
                for word in words {
                    if current.len() + word.len() + 1 > max_chars && !current.is_empty() {
                        lines.push(current);
                        current = word.to_string();
                    } else {
                        if !current.is_empty() {
                            current.push(' ');
                        }
                        current.push_str(word);
                    }
                }
                if !current.is_empty() {
                    lines.push(current);
                }

                if compact {
                    let max_lines = lines.len().min(2);
                    let line_h = 24i32;
                    let start_y = 207i32.saturating_sub((max_lines as i32 * line_h) / 2);
                    for (i, line) in lines.iter().take(2).enumerate() {
                        draw_text_mut(
                            &mut img,
                            accent,
                            14,
                            start_y + (i as i32 * line_h),
                            scale,
                            &font,
                            line,
                        );
                    }
                } else {
                    let max_lines = lines.len().min(4);
                    let line_h = 32i32;
                    let start_y = 120i32.saturating_sub((max_lines as i32 * line_h) / 2);
                    for (i, line) in lines.iter().take(4).enumerate() {
                        draw_text_mut(
                            &mut img,
                            accent,
                            18,
                            start_y + (i as i32 * line_h),
                            scale,
                            &font,
                            line,
                        );
                    }
                }
            }
        }
    }

    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img).write_to(&mut buf, image::ImageFormat::Png)?;
    Ok(buf.into_inner())
}

fn fetch_ai_rgb_image(
    prompt: &str,
    cache_dir: &Path,
    mode: InteractiveImageMode,
    gemini_cfg: &GeminiConfig,
    client: &Client,
    tx: &Sender<WorkerEvent>,
    label_for_log: &str,
) -> Option<RgbImage> {
    if mode == InteractiveImageMode::TextCard {
        return None;
    }

    let provider_sig = match mode {
        InteractiveImageMode::Gemini => format!("gemini:{}", gemini_cfg.image_model),
        InteractiveImageMode::Pollinations => "pollinations".to_string(),
        InteractiveImageMode::TextCard => "none".to_string(),
    };

    let mut hasher = Sha256::new();
    hasher.update(format!("raw_ai_v1_{}_{}", provider_sig, prompt).as_bytes());
    let hash = format!("{:x}", hasher.finalize());
    let cached_path = cache_dir.join(format!("raw_img_{}.png", &hash[..16]));

    if cached_path.exists() {
        if let Ok(bytes) = fs::read(&cached_path) {
            if let Ok(img) = image::load_from_memory(&bytes) {
                return Some(img.resize_exact(320, 240, image::imageops::FilterType::Lanczos3).to_rgb8());
            }
        }
    }

    let mut fetched_bytes: Option<Vec<u8>> = None;

    if mode == InteractiveImageMode::Gemini && !gemini_cfg.api_key.trim().is_empty() {
        let _ = tx.send(WorkerEvent::Log(format!(
            "🎨 Illustration Gemini : \"{}\"...",
            label_for_log
        )));
        match gemini::generate_image(client, &gemini_cfg.api_key, &gemini_cfg.image_model, prompt, "4:3") {
            Ok(bytes) => fetched_bytes = Some(bytes),
            Err(e) => {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "⚠️ Gemini image échoué ({}) — fallback Pollinations...",
                    e
                )));
            }
        }
    }

    if fetched_bytes.is_none() {
        let _ = tx.send(WorkerEvent::Log(format!(
            "🎨 Illustration Pollinations : \"{}\"...",
            label_for_log
        )));
        let encoded = urlencoding::encode(prompt);
        let url = format!(
            "https://image.pollinations.ai/prompt/{}?width=320&height=240&nologo=true&seed=42",
            encoded
        );
        if let Ok(resp) = client.get(&url).send() {
            if resp.status().is_success() {
                if let Ok(bytes) = resp.bytes() {
                    fetched_bytes = Some(bytes.to_vec());
                }
            }
        }
    }

    if let Some(bytes) = fetched_bytes {
        if let Ok(decoded) = image::load_from_memory(&bytes) {
            let resized = decoded.resize_exact(320, 240, image::imageops::FilterType::Lanczos3).to_rgb8();
            let mut png_buf = Cursor::new(Vec::new());
            if image::DynamicImage::ImageRgb8(resized.clone())
                .write_to(&mut png_buf, image::ImageFormat::Png)
                .is_ok()
            {
                let _ = fs::write(&cached_path, png_buf.into_inner());
            }
            return Some(resized);
        }
    }

    let _ = tx.send(WorkerEvent::Log(format!(
        "⚠️ Aucune illustration IA obtenue pour \"{}\" (carte texte utilisée, non mise en cache).",
        label_for_log
    )));
    None
}

fn synthesize_normalized_tts_bytes(
    text: &str,
    voice: TtsVoice,
    cache_dir: &Path,
    engine_dir: &Path,
    http_client: &Client,
    boost_db: f64,
    has_ffmpeg: bool,
) -> Result<Vec<u8>> {
    let safe_text = if text.trim().is_empty() { "Choix" } else { text.trim() };
    let mut hasher = Sha256::new();
    hasher.update(format!("itts_v1_{}_{}_{:.1}", voice.cache_key(), safe_text, boost_db).as_bytes());
    let hash = format!("{:x}", hasher.finalize());
    let cached_mp3 = cache_dir.join(format!("tts_{}.mp3", &hash[..16]));

    if is_valid_mp3_file(&cached_mp3, 512) {
        return Ok(fs::read(&cached_mp3)?);
    }

    let raw_tmp = cache_dir.join(format!("tmp_in_{}.mp3", &hash[..8]));
    let out_tmp = cache_dir.join(format!("tmp_out_{}.mp3", &hash[..8]));
    let _ = fs::remove_file(&raw_tmp);
    let _ = fs::remove_file(&out_tmp);

    synthesize_raw_tts_to_file(safe_text, voice, engine_dir, http_client, &raw_tmp)?;

    if has_ffmpeg {
        let filter = format!(
            "dynaudnorm=f=100:g=7:p=0.95,volume={}dB,alimiter=limit=0.98",
            boost_db
        );
        let mut cmd = Command::new(get_ffmpeg_bin());
        configure_background_cmd(&mut cmd);
        let status = cmd
            .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&raw_tmp)
            .args([
                "-vn", "-ac", "1", "-ar", "44100", "-af", &filter, "-c:a", "libmp3lame", "-b:a",
                "128k", "-id3v2_version", "3", "-write_xing", "1",
            ])
            .arg(&out_tmp)
            .status();

        if status.map(|s| s.success()).unwrap_or(false) && is_valid_mp3_file(&out_tmp, 512) {
            fs::rename(&out_tmp, &cached_mp3)?;
        } else {
            let _ = fs::remove_file(&out_tmp);
            fs::rename(&raw_tmp, &cached_mp3)?;
        }
        let _ = fs::remove_file(&raw_tmp);
    } else {
        fs::rename(&raw_tmp, &cached_mp3)?;
    }

    Ok(fs::read(&cached_mp3)?)
}

fn ensure_silence_mp3(cache_dir: &Path) -> Result<PathBuf> {
    let silence_path = cache_dir.join("silence_350ms.mp3");
    if is_valid_mp3_file(&silence_path, 256) {
        return Ok(silence_path);
    }
    let mut cmd = Command::new(get_ffmpeg_bin());
    configure_background_cmd(&mut cmd);
    let status = cmd
        .args([
            "-nostdin",
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=mono",
            "-t",
            "0.35",
            "-c:a",
            "libmp3lame",
            "-b:a",
            "128k",
        ])
        .arg(&silence_path)
        .status()?;
    if !status.success() {
        anyhow::bail!("Impossible de générer le fichier de pause FFmpeg.");
    }
    Ok(silence_path)
}

fn synthesize_scene_audio_mp3(
    scene: &StoryScene,
    characters: &[StoryCharacter],
    cache_dir: &Path,
    engine_dir: &Path,
    http_client: &Client,
    boost_db: f64,
    has_ffmpeg: bool,
    tx: &Sender<WorkerEvent>,
) -> Result<Vec<u8>> {
    fs::create_dir_all(cache_dir)?;

    let mut segments: Vec<(TtsVoice, String)> = Vec::new();
    for line in &scene.dialogues {
        if line.text.trim().is_empty() {
            continue;
        }
        let profile = characters
            .iter()
            .find(|c| c.id == line.speaker_id)
            .map(|c| c.voice_profile.as_str())
            .unwrap_or("narrator");
        segments.push((voice_for_profile(profile), line.text.trim().to_string()));
    }
    if let Some(announce) = scene.unlock_announcement.as_deref() {
        if !announce.trim().is_empty() {
            segments.push((TtsVoice::VivienneStoryteller, announce.trim().to_string()));
        }
    }
    if segments.is_empty() {
        segments.push((TtsVoice::VivienneStoryteller, scene.title.clone()));
    }

    let mut hasher = Sha256::new();
    hasher.update(format!("scene_v1_{:.1}_", boost_db).as_bytes());
    for (v, t) in &segments {
        hasher.update(format!("{}|{}||", v.cache_key(), t).as_bytes());
    }
    let hash = format!("{:x}", hasher.finalize());
    let cached_scene = cache_dir.join(format!("scene_{}.mp3", &hash[..16]));
    if is_valid_mp3_file(&cached_scene, 1024) {
        return Ok(fs::read(&cached_scene)?);
    }

    let _ = tx.send(WorkerEvent::Log(format!(
        "🎙️ Scène multi-voix \"{}\" ({} répliques)...",
        scene.title,
        segments.len()
    )));

    let mut line_paths: Vec<PathBuf> = Vec::new();
    for (idx, (voice, text)) in segments.iter().enumerate() {
        let mut lh = Sha256::new();
        lh.update(format!("sline_v1_{}_{}", voice.cache_key(), text).as_bytes());
        let lhash = format!("{:x}", lh.finalize());
        let line_path = cache_dir.join(format!("line_{}.mp3", &lhash[..16]));

        if !is_valid_mp3_file(&line_path, 512) {
            let raw_tmp = cache_dir.join(format!("tmp_sline_in_{}_{}.mp3", &hash[..6], idx));
            let _ = fs::remove_file(&raw_tmp);
            synthesize_raw_tts_to_file(text, *voice, engine_dir, http_client, &raw_tmp)?;
            if has_ffmpeg {
                let mut cmd = Command::new(get_ffmpeg_bin());
                configure_background_cmd(&mut cmd);
                let ok = cmd
                    .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
                    .arg(&raw_tmp)
                    .args([
                        "-vn", "-ac", "1", "-ar", "44100", "-c:a", "libmp3lame", "-b:a", "128k",
                    ])
                    .arg(&line_path)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if ok && is_valid_mp3_file(&line_path, 256) {
                    let _ = fs::remove_file(&raw_tmp);
                } else {
                    fs::rename(&raw_tmp, &line_path)?;
                }
            } else {
                fs::rename(&raw_tmp, &line_path)?;
            }
        }
        line_paths.push(line_path);
    }

    if has_ffmpeg && line_paths.len() > 1 {
        let silence_path = ensure_silence_mp3(cache_dir)?;
        let concat_txt = cache_dir.join(format!("concat_{}.txt", &hash[..8]));
        let mut list_content = String::new();
        let escape_concat_path = |p: &Path| -> String {
            p.to_string_lossy().replace('\\', "/").replace('\'', "'\\''")
        };

        for (i, lp) in line_paths.iter().enumerate() {
            if i > 0 {
                list_content.push_str(&format!("file '{}'\n", escape_concat_path(&silence_path)));
            }
            list_content.push_str(&format!("file '{}'\n", escape_concat_path(lp)));
        }
        fs::write(&concat_txt, list_content)?;

        let tmp_scene = cache_dir.join(format!("tmp_scene_{}.mp3", &hash[..8]));
        let _ = fs::remove_file(&tmp_scene);
        let filter = format!(
            "dynaudnorm=f=150:g=13:p=0.95:m=12.0,volume={}dB,alimiter=limit=0.98:attack=5:release=50",
            boost_db
        );

        let mut cmd = Command::new(get_ffmpeg_bin());
        configure_background_cmd(&mut cmd);
        let status = cmd
            .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i"])
            .arg(&concat_txt)
            .args([
                "-vn", "-ac", "1", "-ar", "44100", "-af", &filter, "-c:a", "libmp3lame", "-b:a",
                "128k", "-id3v2_version", "3", "-write_xing", "1",
            ])
            .arg(&tmp_scene)
            .status();

        let _ = fs::remove_file(&concat_txt);
        if status.map(|s| s.success()).unwrap_or(false) && is_valid_mp3_file(&tmp_scene, 1024) {
            fs::rename(&tmp_scene, &cached_scene)?;
            return Ok(fs::read(&cached_scene)?);
        }
        let _ = fs::remove_file(&tmp_scene);
    } else if has_ffmpeg && line_paths.len() == 1 {
        let tmp_scene = cache_dir.join(format!("tmp_scene_{}.mp3", &hash[..8]));
        let filter = format!(
            "dynaudnorm=f=150:g=13:p=0.95:m=12.0,volume={}dB,alimiter=limit=0.98:attack=5:release=50",
            boost_db
        );
        let mut cmd = Command::new(get_ffmpeg_bin());
        configure_background_cmd(&mut cmd);
        let status = cmd
            .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&line_paths[0])
            .args([
                "-vn", "-ac", "1", "-ar", "44100", "-af", &filter, "-c:a", "libmp3lame", "-b:a",
                "128k", "-id3v2_version", "3", "-write_xing", "1",
            ])
            .arg(&tmp_scene)
            .status();
        if status.map(|s| s.success()).unwrap_or(false) && is_valid_mp3_file(&tmp_scene, 512) {
            fs::rename(&tmp_scene, &cached_scene)?;
            return Ok(fs::read(&cached_scene)?);
        }
        let _ = fs::remove_file(&tmp_scene);
    }

    // Fallback sans FFmpeg : concaténation directe des octets MP3
    let mut raw_bytes = Vec::new();
    for lp in line_paths {
        if let Ok(b) = fs::read(lp) {
            raw_bytes.extend_from_slice(&b);
        }
    }
    fs::write(&cached_scene, &raw_bytes)?;
    Ok(raw_bytes)
}

fn build_interactive_pack_from_blueprint(
    bp_input: &StoryBlueprint,
    cfg: &InteractiveBuildConfig,
    engine_dir: &Path,
    tx: &Sender<WorkerEvent>,
) -> Result<PathBuf> {
    let mut bp = bp_input.clone();
    let report = validate_and_repair_blueprint(&mut bp);
    if !report.errors.is_empty() {
        anyhow::bail!("Scénario invalide : {}", report.errors.join(" | "));
    }

    ensure_edge_tts_installed(engine_dir, tx);
    let has_ffmpeg = check_ffmpeg_available();

    let output_parent = cfg
        .output_zip
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let cache_dir = output_parent
        .join(".lunii_interactive_cache")
        .join(slugify_filename(&bp.title));
    fs::create_dir_all(&cache_dir)?;

    let client = Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .build()?;

    let mut assets: Vec<AssetEntry> = Vec::new();
    let mut add_asset = |ext: &str, data: Vec<u8>| -> String {
        let name = format!("{}.{}", Uuid::new_v4(), ext);
        assets.push(AssetEntry {
            zip_filename: name.clone(),
            data,
        });
        name
    };

    let _ = tx.send(WorkerEvent::Progress(0.08, "Génération de la couverture FLAM...".into()));

    // 1. Couverture + jaquette couleur FLAM (thumbnail.png sans bandeau texte)
    let cover_prompt = format!(
        "{}, {}. Children storybook cover art, vibrant colorful lighting, centered composition, no text, no letters",
        bp.visual_style, bp.cover_prompt
    );
    let cover_bg = fetch_ai_rgb_image(
        &cover_prompt,
        &cache_dir,
        cfg.image_mode,
        &cfg.gemini_cfg,
        &client,
        tx,
        &bp.title,
    );
    let cover_png_bytes = render_card_image_png(
        cover_bg.as_ref(),
        &bp.title,
        Rgb([255, 205, 60]),
        true,
    )?;
    let thumb_source_bytes = if let Some(ref bg) = cover_bg {
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(bg.clone()).write_to(&mut buf, image::ImageFormat::Png)?;
        buf.into_inner()
    } else {
        cover_png_bytes.clone()
    };
    let thumbnail_png = build_flam_thumbnail_png(&thumb_source_bytes)?;

    if cfg.target_format == TargetFormat::FlamNative {
        let ffmpeg_bin = get_ffmpeg_bin();
        let cover_image = if let Some(ref bg) = cover_bg {
            image::DynamicImage::ImageRgb8(bg.clone())
        } else {
            image::load_from_memory(&cover_png_bytes)
                .unwrap_or_else(|_| image::DynamicImage::ImageRgb8(RgbImage::from_pixel(320, 212, Rgb([22, 34, 62]))))
        };

        let mut flam_scenes = Vec::new();
        let total = bp.scenes.len().max(1);
        for (s_idx, scene) in bp.scenes.iter().enumerate() {
            let p = 0.12 + 0.80 * (s_idx as f32 / total as f32);
            let _ = tx.send(WorkerEvent::Progress(
                p,
                format!("Scène FLAM : {}", scene.title),
            ));
            let s_prompt = format!(
                "{}, {}. No text, no letters, centered subject, high contrast",
                bp.visual_style, scene.image_prompt
            );
            let scene_bg = fetch_ai_rgb_image(
                &s_prompt,
                &cache_dir,
                cfg.image_mode,
                &cfg.gemini_cfg,
                &client,
                tx,
                &scene.title,
            );
            let s_img = if let Some(bg) = scene_bg {
                image::DynamicImage::ImageRgb8(bg)
            } else {
                let fallback_png = render_card_image_png(
                    None,
                    &scene.title,
                    Rgb([90, 190, 255]),
                    false,
                )?;
                image::load_from_memory(&fallback_png).unwrap_or_else(|_| cover_image.clone())
            };

            let raw_mp3 = synthesize_scene_audio_mp3(
                scene,
                &bp.characters,
                &cache_dir,
                engine_dir,
                &client,
                cfg.boost_db,
                has_ffmpeg,
                tx,
            )?;
            let stereo_mp3 = if has_ffmpeg {
                let mut h = Sha256::new();
                h.update(scene.id.as_bytes());
                h.update((raw_mp3.len() as u64).to_le_bytes());
                let key = format!("{:x}", h.finalize());
                flam_native::transcode_mp3_for_flam_stereo(
                    Path::new(&ffmpeg_bin),
                    &raw_mp3,
                    &cache_dir,
                    &key[..20],
                )
                .unwrap_or(raw_mp3)
            } else {
                raw_mp3
            };

            flam_scenes.push(flam_native::FlamInteractiveSceneAsset {
                scene_id: scene.id.clone(),
                image: s_img,
                mp3_bytes: stereo_mp3,
            });
        }

        let _ = tx.send(WorkerEvent::Progress(
            0.96,
            "Création de l'histoire interactive native FLAM (.plain.pk)...".into(),
        ));
        let existing_uuid = if cfg.output_zip.exists() {
            read_plain_pk_uuid_and_title(&cfg.output_zip)
                .and_then(|(u, _)| Uuid::parse_str(&u).ok())
        } else {
            None
        };
        let pack_data = flam_native::FlamInteractivePackData {
            uuid: existing_uuid,
            blueprint: bp.clone(),
            author: "Lunii Pack Builder".into(),
            cover_image,
            scenes: flam_scenes,
        };
        let uuid = flam_native::build_flam_interactive_pack(&cfg.output_zip, &pack_data)?;
        let _ = tx.send(WorkerEvent::Log(format!(
            "🔥 Histoire interactive native FLAM créée : {:?} ({} scènes, {} quêtes Lua, UUID: {})",
            cfg.output_zip,
            bp.scenes.len(),
            bp.quests.len(),
            uuid
        )));
        let _ = tx.send(WorkerEvent::PackCreated(cfg.output_zip.clone()));

        if cfg.auto_sync_after_build {
            let _ = tx.send(WorkerEvent::Progress(
                0.99,
                "Chiffrement (.lua -> .lsf) et transfert USB sur la FLAM...".into(),
            ));
            run_lunii_qt_bridge_cmd(
                engine_dir,
                &["import", &cfg.output_zip.to_string_lossy()],
                tx,
            );
        }
        return Ok(cfg.output_zip.clone());
    }

    let cover_tts_bytes = synthesize_normalized_tts_bytes(
        &bp.title,
        TtsVoice::VivienneStoryteller,
        &cache_dir,
        engine_dir,
        &client,
        cfg.boost_db,
        has_ffmpeg,
    )?;
    let cover_image = add_asset("png", cover_png_bytes);
    let cover_tts = add_asset("mp3", cover_tts_bytes);

    // 2. Écran « Rejouer l'aventure »
    let replay_png_bytes = render_card_image_png(
        cover_bg.as_ref(),
        "Rejouer l'aventure",
        Rgb([255, 205, 60]),
        false,
    )?;
    let replay_tts_bytes = synthesize_normalized_tts_bytes(
        "Rejouer l'aventure",
        TtsVoice::VivienneStoryteller,
        &cache_dir,
        engine_dir,
        &client,
        cfg.boost_db,
        has_ffmpeg,
    )?;
    let replay_image = add_asset("png", replay_png_bytes);
    let replay_tts = add_asset("mp3", replay_tts_bytes);

    // 3. Scènes et choix
    let mut scene_images = BTreeMap::new();
    let mut scene_audios = BTreeMap::new();
    let mut choice_images = BTreeMap::new();
    let mut choice_tts = BTreeMap::new();
    let mut locked_choice_images = BTreeMap::new();
    let mut locked_choice_tts = BTreeMap::new();
    let mut locked_hint_audios = BTreeMap::new();

    let total = bp.scenes.len().max(1);
    for (s_idx, scene) in bp.scenes.iter().enumerate() {
        let p = 0.12 + 0.80 * (s_idx as f32 / total as f32);
        let _ = tx.send(WorkerEvent::Progress(p, format!("Scène : {}", scene.title)));

        let s_prompt = format!(
            "{}, {}. No text, no letters, centered subject, high contrast",
            bp.visual_style, scene.image_prompt
        );
        let scene_bg = fetch_ai_rgb_image(
            &s_prompt,
            &cache_dir,
            cfg.image_mode,
            &cfg.gemini_cfg,
            &client,
            tx,
            &scene.title,
        );
        let s_png = render_card_image_png(
            scene_bg.as_ref(),
            &scene.title,
            Rgb([90, 190, 255]),
            true,
        )?;
        scene_images.insert(scene.id.clone(), add_asset("png", s_png));

        let s_mp3 = synthesize_scene_audio_mp3(
            scene,
            &bp.characters,
            &cache_dir,
            engine_dir,
            &client,
            cfg.boost_db,
            has_ffmpeg,
            tx,
        )?;
        scene_audios.insert(scene.id.clone(), add_asset("mp3", s_mp3));

        for (c_idx, choice) in scene.choices.iter().enumerate() {
            let c_bg = if cfg.ai_choice_images && choice.image_prompt.is_some() {
                let cp = format!(
                    "{}, {}. No text, no letters, centered subject",
                    bp.visual_style,
                    choice.image_prompt.as_deref().unwrap_or("")
                );
                fetch_ai_rgb_image(
                    &cp,
                    &cache_dir,
                    cfg.image_mode,
                    &cfg.gemini_cfg,
                    &client,
                    tx,
                    &choice.label,
                )
            } else {
                scene_bg.clone()
            };

            let c_png = render_card_image_png(
                c_bg.as_ref(),
                &choice.label,
                Rgb([120, 230, 160]),
                cfg.ai_choice_images && choice.image_prompt.is_some(),
            )?;
            choice_images.insert((scene.id.clone(), c_idx), add_asset("png", c_png));

            let c_mp3 = synthesize_normalized_tts_bytes(
                &choice.label,
                TtsVoice::VivienneStoryteller,
                &cache_dir,
                engine_dir,
                &client,
                cfg.boost_db,
                has_ffmpeg,
            )?;
            choice_tts.insert((scene.id.clone(), c_idx), add_asset("mp3", c_mp3));

            if choice.requires_quest.is_some() {
                if let Some(hint) = choice.locked_hint_text.as_deref().filter(|h| !h.trim().is_empty()) {
                    let locked_png = render_card_image_png(
                        c_bg.as_ref(),
                        &format!("Verrouillé : {}", choice.label),
                        Rgb([255, 140, 90]),
                        false,
                    )?;
                    locked_choice_images
                        .insert((scene.id.clone(), c_idx), add_asset("png", locked_png));

                    let l_mp3 = synthesize_normalized_tts_bytes(
                        &format!("{}, verrouillé", choice.label),
                        TtsVoice::VivienneStoryteller,
                        &cache_dir,
                        engine_dir,
                        &client,
                        cfg.boost_db,
                        has_ffmpeg,
                    )?;
                    locked_choice_tts.insert((scene.id.clone(), c_idx), add_asset("mp3", l_mp3));

                    let h_mp3 = synthesize_normalized_tts_bytes(
                        hint,
                        TtsVoice::VivienneStoryteller,
                        &cache_dir,
                        engine_dir,
                        &client,
                        cfg.boost_db,
                        has_ffmpeg,
                    )?;
                    locked_hint_audios.insert((scene.id.clone(), c_idx), add_asset("mp3", h_mp3));
                }
            }
        }
    }

    let compiled_assets = CompiledStoryAssets {
        cover_image,
        cover_tts,
        replay_image,
        replay_tts,
        scene_images,
        scene_audios,
        choice_images,
        choice_tts,
        locked_choice_images,
        locked_choice_tts,
        locked_hint_audios,
    };

    let story_pack = compile_blueprint_to_studio_pack(&bp, &compiled_assets)?;

    let _ = tx.send(WorkerEvent::Progress(0.96, "Création de l'archive .ZIP FLAM...".into()));
    let zip_file = File::create(&cfg.output_zip)?;
    let mut zip = ZipWriter::new(zip_file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let story_json = serde_json::to_string_pretty(&story_pack)?;
    zip.start_file("story.json", options)?;
    zip.write_all(story_json.as_bytes())?;

    zip.start_file("thumbnail.png", options)?;
    zip.write_all(&thumbnail_png)?;

    for asset in assets {
        zip.start_file(format!("assets/{}", asset.zip_filename), options)?;
        zip.write_all(&asset.data)?;
    }
    zip.finish()?;

    let _ = tx.send(WorkerEvent::Log(format!(
        "✅ Histoire interactive FLAM créée : {:?} ({} scènes, {} états, {} quêtes débloquables)",
        cfg.output_zip,
        report.reachable_scenes,
        report.compiled_states,
        report.unlockable_quests.len()
    )));
    let _ = tx.send(WorkerEvent::PackCreated(cfg.output_zip.clone()));

    if cfg.auto_sync_after_build {
        let _ = tx.send(WorkerEvent::Progress(
            0.99,
            "Transfert USB et chiffrement vers la FLAM via Lunii.QT...".into(),
        ));
        run_lunii_qt_bridge_cmd(
            engine_dir,
            &["import", &cfg.output_zip.to_string_lossy()],
            tx,
        );
    }

    Ok(cfg.output_zip.clone())
}

// ============================================================================
// 5. Intégration & Installation Blindée de o-daneel/Lunii.QT
// ============================================================================

fn parse_python3_version_output(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Some(idx) = trimmed.find("Python 3.") {
        let rest = &trimmed[idx..];
        let version: String = rest
            .lines()
            .next()
            .unwrap_or(rest)
            .trim()
            .to_string();
        if !version.is_empty() {
            return Some(version);
        }
    }
    None
}

fn probe_python_candidate(bin: &Path, prefix_args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(bin);
    configure_background_cmd(&mut cmd);
    for arg in prefix_args {
        cmd.arg(arg);
    }
    let output = cmd.arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_python3_version_output(&stdout)
        .or_else(|| parse_python3_version_output(&stderr))
}

fn find_system_python_cmd() -> Option<(PathBuf, Vec<&'static str>, String)> {
    let mut candidates: Vec<(PathBuf, Vec<&'static str>)> = vec![(PathBuf::from("python"), vec![])];
    if cfg!(windows) {
        candidates.push((PathBuf::from("py"), vec!["-3"]));
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            for ver in ["Python313", "Python312", "Python311", "Python310"] {
                let p = PathBuf::from(&local_app)
                    .join("Programs")
                    .join("Python")
                    .join(ver)
                    .join("python.exe");
                if p.exists() {
                    candidates.push((p, vec![]));
                }
            }
        }
        for ver in ["Python313", "Python312", "Python311", "Python310"] {
            let p = PathBuf::from(r"C:\Program Files").join(ver).join("python.exe");
            if p.exists() {
                candidates.push((p, vec![]));
            }
        }
    } else {
        candidates.push((PathBuf::from("python3"), vec![]));
    }

    for (bin, args) in candidates {
        if let Some(version) = probe_python_candidate(&bin, &args) {
            return Some((bin, args, version));
        }
    }
    None
}

fn detect_python_version(engine_dir: &Path) -> Option<String> {
    if cfg!(windows) {
        let embed_py = engine_dir.join("python_embed").join("python.exe");
        if embed_py.exists() {
            if let Some(v) = probe_python_candidate(&embed_py, &[]) {
                return Some(v);
            }
        }
        let venv_py = engine_dir.join(".venv").join("Scripts").join("python.exe");
        if venv_py.exists() {
            if let Some(v) = probe_python_candidate(&venv_py, &[]) {
                return Some(v);
            }
        }
    } else {
        let venv_py = engine_dir.join(".venv").join("bin").join("python");
        if venv_py.exists() {
            if let Some(v) = probe_python_candidate(&venv_py, &[]) {
                return Some(v);
            }
        }
    }
    find_system_python_cmd().map(|(_, _, v)| v)
}

fn detect_deps_status(engine_dir: &Path) -> DepsStatus {
    let ffmpeg_ok = check_ffmpeg_available();
    let py_ver = detect_python_version(engine_dir);
    let source_ok = engine_dir.join("lunii-qt.py").exists();
    let portable_ok = find_portable_lunii_qt_exe(engine_dir).is_some();
    DepsStatus {
        ffmpeg_ok,
        python_ok: py_ver.is_some(),
        python_label: py_ver.unwrap_or_default(),
        lunii_qt_ok: source_ok || portable_ok,
    }
}

fn get_venv_python(engine_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        let embed_py = engine_dir.join("python_embed").join("python.exe");
        if embed_py.exists() {
            return embed_py;
        }
        let p = engine_dir.join(".venv").join("Scripts").join("python.exe");
        if p.exists() {
            return p;
        }
    } else {
        let p = engine_dir.join(".venv").join("bin").join("python");
        if p.exists() {
            return p;
        }
    }
    if let Some((bin, args, _)) = find_system_python_cmd() {
        if args.is_empty() {
            return bin;
        }
    }
    PathBuf::from("python")
}

fn find_portable_lunii_qt_exe(engine_dir: &Path) -> Option<PathBuf> {
    let direct = engine_dir.join("portable").join("lunii-qt.exe");
    if direct.exists() {
        return Some(direct);
    }
    if let Ok(entries) = fs::read_dir(engine_dir.join("portable")) {
        for entry in entries.flatten() {
            let sub = entry.path().join("lunii-qt.exe");
            if sub.exists() {
                return Some(sub);
            }
        }
    }
    None
}

fn ensure_bridge_script(engine_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(engine_dir)?;
    let script_path = engine_dir.join("rust_lunii_bridge.py");
    fs::write(&script_path, PYTHON_BRIDGE_SCRIPT)?;
    Ok(script_path)
}

fn extract_zip_bytes(bytes: &[u8], target_dir: &Path, strip_top_dir: bool) -> Result<()> {
    fs::create_dir_all(target_dir)?;
    let reader = Cursor::new(bytes);
    let mut archive = ZipArchive::new(reader)?;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let Some(enclosed) = file.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };

        let rel_path = if strip_top_dir {
            let mut comps = enclosed.components();
            comps.next();
            comps.as_path().to_path_buf()
        } else {
            enclosed
        };

        if rel_path.as_os_str().is_empty() {
            continue;
        }

        let out_path = target_dir.join(rel_path);
        if file.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            std::io::copy(&mut file, &mut out_file)?;
        }
    }
    Ok(())
}

fn compile_lunii_qt_ui_and_resources(engine_dir: &Path, tx: &Sender<WorkerEvent>) {
    let scripts_dir = if cfg!(windows) {
        engine_dir.join(".venv").join("Scripts")
    } else {
        engine_dir.join(".venv").join("bin")
    };

    let uic_bin = scripts_dir.join(if cfg!(windows) { "pyside6-uic.exe" } else { "pyside6-uic" });
    let rcc_bin = scripts_dir.join(if cfg!(windows) { "pyside6-rcc.exe" } else { "pyside6-rcc" });
    let lrel_bin = scripts_dir.join(if cfg!(windows) {
        "pyside6-lrelease.exe"
    } else {
        "pyside6-lrelease"
    });

    if uic_bin.exists() {
        let _ = tx.send(WorkerEvent::Log(
            "🔨 Compilation des interfaces Qt (main_ui.py, nm_ui.py)...".into(),
        ));
        for (src, dst) in [
            ("pkg/ui/main.ui", "pkg/ui/main_ui.py"),
            ("pkg/ui/nm.ui", "pkg/ui/nm_ui.py"),
        ] {
            if engine_dir.join(src).exists() {
                let mut cmd = Command::new(&uic_bin);
                configure_background_cmd(&mut cmd);
                let _ = cmd.current_dir(engine_dir).args([src, "-o", dst]).status();
            }
        }
    }

    if rcc_bin.exists() && engine_dir.join("resources.qrc").exists() {
        let _ = tx.send(WorkerEvent::Log(
            "🔨 Compilation des icônes Qt (resources_rc.py)...".into(),
        ));
        let mut cmd = Command::new(&rcc_bin);
        configure_background_cmd(&mut cmd);
        let _ = cmd
            .current_dir(engine_dir)
            .args(["resources.qrc", "-o", "resources_rc.py"])
            .status();
    }

    if lrel_bin.exists() && engine_dir.join("locales/fr_FR.ts").exists() {
        let mut cmd = Command::new(&lrel_bin);
        configure_background_cmd(&mut cmd);
        let _ = cmd.current_dir(engine_dir).args(["locales/fr_FR.ts"]).status();
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write_probe.tmp");
    match File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn install_ffmpeg_blocking(
    target_dir: &Path,
    fallback_dir: &Path,
    tx: &Sender<WorkerEvent>,
) -> Result<PathBuf> {
    if !cfg!(windows) {
        anyhow::bail!(
            "Installation automatique FFmpeg réservée à Windows. Installez ffmpeg via votre gestionnaire de paquets (brew/apt)."
        );
    }

    let dest_dir = if is_dir_writable(target_dir) {
        target_dir.to_path_buf()
    } else if is_dir_writable(fallback_dir) {
        fallback_dir.to_path_buf()
    } else {
        anyhow::bail!(
            "Aucun dossier accessible en écriture pour installer ffmpeg.exe ({} / {}).",
            target_dir.display(),
            fallback_dir.display()
        );
    };

    let http = Client::builder()
        .timeout(Duration::from_secs(300))
        .user_agent("Lunii-FLAM-Studio/1.0")
        .build()
        .unwrap_or_default();

    let urls = [
        "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
        "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
    ];

    let zip_tmp = dest_dir.join("ffmpeg_download.zip.tmp");
    let mut downloaded = false;
    let mut last_err = String::new();

    for url in urls {
        let _ = tx.send(WorkerEvent::Progress(
            0.05,
            "Téléchargement de FFmpeg (Windows statique)...".into(),
        ));
        let _ = tx.send(WorkerEvent::Log(format!("🌐 Téléchargement de {}...", url)));

        let mut resp = match http.get(url).send() {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                last_err = format!("HTTP {}", r.status());
                let _ = tx.send(WorkerEvent::Log(format!(
                    "⚠️ Source indisponible ({}), essai du miroir suivant...",
                    last_err
                )));
                continue;
            }
            Err(e) => {
                last_err = e.to_string();
                let _ = tx.send(WorkerEvent::Log(format!(
                    "⚠️ Erreur téléchargement ({}), essai du miroir suivant...",
                    last_err
                )));
                continue;
            }
        };

        let total_opt = resp.content_length();
        let mut out_file = match File::create(&zip_tmp) {
            Ok(f) => f,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };

        let mut buf = vec![0u8; 64 * 1024];
        let mut bytes_read: u64 = 0;
        let mut last_reported_mb: u64 = 0;
        let mut read_ok = true;

        loop {
            match resp.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = out_file.write_all(&buf[..n]) {
                        last_err = e.to_string();
                        read_ok = false;
                        break;
                    }
                    bytes_read += n as u64;
                    let mb = bytes_read / (1024 * 1024);
                    if mb > last_reported_mb {
                        last_reported_mb = mb;
                        let (ratio, label) = if let Some(total) = total_opt.filter(|&t| t > 0) {
                            let frac = (bytes_read as f32 / total as f32).clamp(0.0, 1.0);
                            (
                                0.05 + frac * 0.70,
                                format!(
                                    "Téléchargement FFmpeg : {} / {} Mo",
                                    mb,
                                    total / (1024 * 1024)
                                ),
                            )
                        } else {
                            let frac = (mb as f32 / 110.0).clamp(0.0, 0.95);
                            (
                                0.05 + frac * 0.70,
                                format!("Téléchargement FFmpeg : {} Mo...", mb),
                            )
                        };
                        let _ = tx.send(WorkerEvent::Progress(ratio, label));
                    }
                }
                Err(e) => {
                    last_err = e.to_string();
                    read_ok = false;
                    break;
                }
            }
        }

        drop(out_file);
        if read_ok && bytes_read > 1_000_000 {
            downloaded = true;
            break;
        }
        let _ = fs::remove_file(&zip_tmp);
    }

    if !downloaded {
        let _ = fs::remove_file(&zip_tmp);
        let msg = format!(
            "Échec du téléchargement de FFmpeg ({}). Installez-le manuellement avec : winget install Gyan.FFmpeg",
            last_err
        );
        let _ = tx.send(WorkerEvent::Log(format!("❌ {}", msg)));
        anyhow::bail!("{}", msg);
    }

    let _ = tx.send(WorkerEvent::Progress(
        0.82,
        "Extraction de ffmpeg.exe...".into(),
    ));
    let _ = tx.send(WorkerEvent::Log(
        "📦 Extraction de ffmpeg.exe depuis l'archive...".into(),
    ));

    let ffmpeg_tmp = dest_dir.join("ffmpeg.exe.tmp");
    let ffmpeg_dest = dest_dir.join("ffmpeg.exe");
    let _ = fs::remove_file(&ffmpeg_tmp);

    let extract_res: Result<()> = (|| {
        let file = File::open(&zip_tmp)?;
        let mut archive = ZipArchive::new(file)?;
        let mut found = false;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let name = entry.name().replace('\\', "/").to_ascii_lowercase();
            if name.ends_with("/bin/ffmpeg.exe") || name == "bin/ffmpeg.exe" || name == "ffmpeg.exe"
            {
                let mut out = File::create(&ffmpeg_tmp)?;
                std::io::copy(&mut entry, &mut out)?;
                found = true;
                break;
            }
        }
        if !found {
            anyhow::bail!("Binaire ffmpeg.exe introuvable dans l'archive téléchargée.");
        }
        Ok(())
    })();

    let _ = fs::remove_file(&zip_tmp);
    if let Err(e) = extract_res {
        let _ = fs::remove_file(&ffmpeg_tmp);
        let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur extraction FFmpeg : {}", e)));
        return Err(e);
    }

    let _ = fs::remove_file(&ffmpeg_dest);
    fs::rename(&ffmpeg_tmp, &ffmpeg_dest)?;

    let mut verify = Command::new(&ffmpeg_dest);
    configure_background_cmd(&mut verify);
    let ok = verify
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        let _ = fs::remove_file(&ffmpeg_dest);
        anyhow::bail!("ffmpeg.exe extrait mais invalide à l'exécution.");
    }

    let _ = tx.send(WorkerEvent::Log(format!(
        "✅ FFmpeg installé avec succès dans : {}",
        ffmpeg_dest.display()
    )));
    Ok(ffmpeg_dest)
}

fn install_python_blocking(tx: &Sender<WorkerEvent>) -> Result<()> {
    if find_system_python_cmd().is_some() {
        let _ = tx.send(WorkerEvent::Log("✔ Python 3 est déjà installé.".into()));
        return Ok(());
    }
    if !cfg!(windows) {
        anyhow::bail!(
            "Installation automatique Python 3 réservée à Windows. Installez python3 via votre gestionnaire de paquets."
        );
    }

    let _ = tx.send(WorkerEvent::Progress(
        0.15,
        "Installation de Python 3.12 via winget...".into(),
    ));
    let _ = tx.send(WorkerEvent::Log(
        "🐍 Tentative d'installation de Python 3.12 via winget...".into(),
    ));

    let mut winget = Command::new("winget");
    configure_background_cmd(&mut winget);
    let winget_ok = match winget
        .args([
            "install",
            "-e",
            "--id",
            "Python.Python.3.12",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--silent",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(mut child) => {
            if let Some(stdout) = child.stdout.take() {
                for line in BufReader::new(stdout).lines().flatten() {
                    if !line.trim().is_empty() {
                        let _ = tx.send(WorkerEvent::Log(format!("  [winget] {}", line)));
                    }
                }
            }
            if let Some(stderr) = child.stderr.take() {
                for line in BufReader::new(stderr).lines().flatten() {
                    if !line.trim().is_empty() {
                        let _ = tx.send(WorkerEvent::Log(format!("  [winget] {}", line)));
                    }
                }
            }
            child.wait().map(|s| s.success()).unwrap_or(false)
        }
        Err(_) => {
            let _ = tx.send(WorkerEvent::Log(
                "⚠️ winget indisponible, téléchargement de l'installeur officiel python.org...".into(),
            ));
            false
        }
    };

    if !winget_ok || find_system_python_cmd().is_none() {
        let installer_url = "https://www.python.org/ftp/python/3.12.8/python-3.12.8-amd64.exe";
        let installer_path = std::env::temp_dir().join("python-3.12.8-amd64.exe");
        let _ = tx.send(WorkerEvent::Progress(
            0.35,
            "Téléchargement de Python 3.12.8 (python.org)...".into(),
        ));
        let _ = tx.send(WorkerEvent::Log(format!(
            "🌐 Téléchargement de {}...",
            installer_url
        )));

        let http = Client::builder()
            .timeout(Duration::from_secs(180))
            .user_agent("Lunii-FLAM-Studio/1.0")
            .build()
            .unwrap_or_default();

        let bytes = http
            .get(installer_url)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.bytes())
            .map_err(|e| {
                let msg = format!(
                    "Échec téléchargement Python ({}). Installez-le depuis https://www.python.org/downloads/",
                    e
                );
                let _ = tx.send(WorkerEvent::Log(format!("❌ {}", msg)));
                anyhow::anyhow!("{}", msg)
            })?;

        fs::write(&installer_path, &bytes)?;
        let _ = tx.send(WorkerEvent::Progress(
            0.65,
            "Installation silencieuse de Python 3.12 (utilisateur)...".into(),
        ));
        let _ = tx.send(WorkerEvent::Log(
            "⚙️ Exécution de l'installeur Python 3.12 (sans droits admin requis)...".into(),
        ));

        let mut inst = Command::new(&installer_path);
        configure_background_cmd(&mut inst);
        let status = inst
            .args([
                "/quiet",
                "InstallAllUsers=0",
                "PrependPath=1",
                "Include_pip=1",
                "Include_test=0",
            ])
            .status();
        let _ = fs::remove_file(&installer_path);

        if !status.map(|s| s.success()).unwrap_or(false) {
            let msg = "L'installeur Python 3.12 a échoué. Installez Python manuellement depuis https://www.python.org/downloads/";
            let _ = tx.send(WorkerEvent::Log(format!("❌ {}", msg)));
            anyhow::bail!("{}", msg);
        }
    }

    if let Some((_, _, ver)) = find_system_python_cmd() {
        let _ = tx.send(WorkerEvent::Log(format!(
            "✅ {} installé et détecté immédiatement !",
            ver
        )));
        Ok(())
    } else {
        let msg = "Python 3 installé mais non détecté dans cette session. Redémarrez l'application si nécessaire.";
        let _ = tx.send(WorkerEvent::Log(format!("⚠️ {}", msg)));
        anyhow::bail!("{}", msg);
    }
}

fn install_ffmpeg_async(
    engine_dir: PathBuf,
    target_dir: PathBuf,
    fallback_dir: PathBuf,
    tx: Sender<WorkerEvent>,
) {
    thread::spawn(move || {
        let _ = install_ffmpeg_blocking(&target_dir, &fallback_dir, &tx);
        let _ = tx.send(WorkerEvent::DepsStatusUpdated(detect_deps_status(&engine_dir)));
        let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
        let _ = tx.send(WorkerEvent::Finished);
    });
}

fn install_python_async(engine_dir: PathBuf, tx: Sender<WorkerEvent>) {
    thread::spawn(move || {
        let _ = install_python_blocking(&tx);
        let _ = tx.send(WorkerEvent::DepsStatusUpdated(detect_deps_status(&engine_dir)));
        let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
        let _ = tx.send(WorkerEvent::Finished);
    });
}

fn install_missing_deps_async(
    engine_dir: PathBuf,
    target_dir: PathBuf,
    fallback_dir: PathBuf,
    deps: DepsStatus,
    tx: Sender<WorkerEvent>,
) {
    thread::spawn(move || {
        let _ = tx.send(WorkerEvent::Log(
            "🚀 Démarrage de l'installation automatique des composants manquants...".into(),
        ));
        if !deps.python_ok {
            if let Err(e) = install_python_blocking(&tx) {
                let _ = tx.send(WorkerEvent::Log(format!("⚠️ Python 3 : {}", e)));
            }
        }
        if !deps.ffmpeg_ok {
            if let Err(e) = install_ffmpeg_blocking(&target_dir, &fallback_dir, &tx) {
                let _ = tx.send(WorkerEvent::Log(format!("⚠️ FFmpeg : {}", e)));
            }
        }
        if !deps.lunii_qt_ok {
            install_or_update_lunii_qt_blocking(&engine_dir, &tx);
        }
        let updated = detect_deps_status(&engine_dir);
        if updated.all_ready() {
            let _ = tx.send(WorkerEvent::Log(
                "✅ Tous les composants système sont prêts !".into(),
            ));
        } else {
            let _ = tx.send(WorkerEvent::Log(format!(
                "⚠️ Composants encore manquants : {}",
                updated.missing_names().join(", ")
            )));
        }
        let _ = tx.send(WorkerEvent::DepsStatusUpdated(updated));
        let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
        let _ = tx.send(WorkerEvent::Finished);
    });
}

fn install_or_update_lunii_qt_blocking(engine_dir: &Path, tx: &Sender<WorkerEvent>) {
    let http = Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .build()
        .unwrap_or_default();

    let _ = tx.send(WorkerEvent::Progress(
        0.10,
        "Téléchargement des sources de o-daneel/Lunii.QT depuis GitHub...".into(),
    ));
    let _ = tx.send(WorkerEvent::Log(
        "🌐 Téléchargement de https://github.com/o-daneel/Lunii.QT/archive/refs/heads/main.zip...".into(),
    ));

    let src_zip_url = "https://github.com/o-daneel/Lunii.QT/archive/refs/heads/main.zip";
    match http.get(src_zip_url).send().and_then(|r| r.bytes()) {
        Ok(bytes) => {
            if let Err(e) = extract_zip_bytes(&bytes, engine_dir, true) {
                let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur extraction sources : {}", e)));
            } else {
                let _ = tx.send(WorkerEvent::Log("✔ Sources Lunii.QT extraites avec succès.".into()));
            }
        }
        Err(e) => {
            let _ = tx.send(WorkerEvent::Log(format!("❌ Échec téléchargement sources : {}", e)));
        }
    }

    #[cfg(windows)]
    if find_portable_lunii_qt_exe(engine_dir).is_none() {
        let _ = tx.send(WorkerEvent::Progress(
            0.35,
            "Téléchargement du binaire officiel Lunii.Qt-v3.1.4-win64_portable.zip (~40 Mo)...".into(),
        ));
        let _ = tx.send(WorkerEvent::Log(
            "📦 Téléchargement de la Release Portable officielle Windows (v3.1.4)...".into(),
        ));
        let portable_url =
            "https://github.com/o-daneel/Lunii.QT/releases/download/v3.1.4/Lunii.Qt-v3.1.4-win64_portable.zip";
        if let Ok(resp) = http.get(portable_url).send() {
            if resp.status().is_success() {
                if let Ok(bytes) = resp.bytes() {
                    let portable_dir = engine_dir.join("portable");
                    if extract_zip_bytes(&bytes, &portable_dir, false).is_ok() {
                        let _ = tx.send(WorkerEvent::Log(
                            "✔ Binaire portable lunii-qt.exe (v3.1.4) installé !".into(),
                        ));
                    }
                }
            }
        }
    }

    let _ = tx.send(WorkerEvent::Progress(
        0.55,
        "Configuration de l'environnement Python (.venv)...".into(),
    ));
    if !engine_dir.join(".venv").exists() && !engine_dir.join("python_embed").exists() {
        if let Some((py_bin, py_args, py_ver)) = find_system_python_cmd() {
            let _ = tx.send(WorkerEvent::Log(format!(
                "🐍 Création du .venv avec {}...",
                py_ver
            )));
            let mut cmd = Command::new(py_bin);
            configure_background_cmd(&mut cmd);
            for arg in py_args {
                cmd.arg(arg);
            }
            let _ = cmd
                .current_dir(engine_dir)
                .args(["-m", "venv", ".venv"])
                .status();
        } else {
            let _ = tx.send(WorkerEvent::Log(
                "⚠️ Python 3 introuvable : .venv ignoré (le binaire portable reste utilisable).".into(),
            ));
        }
    }

    let py = get_venv_python(engine_dir);
    let _ = tx.send(WorkerEvent::Progress(
        0.75,
        "Installation complète des modules Python (Unidecode, PySide6, pycryptodome, xxtea, pyusb...)...".into(),
    ));

    let mut up_pip = Command::new(&py);
    configure_background_cmd(&mut up_pip);
    let _ = up_pip
        .current_dir(engine_dir)
        .args(["-m", "pip", "install", "--upgrade", "pip", "wheel"])
        .status();

    // Génère un requirements_loose.txt sans les numéros de versions stricts (==...) pour que pip installe tout
    let req_path = engine_dir.join("requirements.txt");
    let loose_req_path = engine_dir.join("requirements_loose.txt");
    if let Ok(req_content) = fs::read_to_string(&req_path) {
        let re_ver = Regex::new(r"[=~<>!]+.*$").unwrap();
        let mut loose_lines: Vec<String> = req_content
            .lines()
            .map(|l| re_ver.replace(l.trim(), "").trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.eq_ignore_ascii_case("ffmpeg"))
            .collect();

        for extra in [
            "Unidecode",
            "pycryptodome",
            "xxtea",
            "mutagen",
            "Pillow",
            "psutil",
            "requests",
            "pyusb",
            "libusb-package",
            "py7zr",
            "ffmpeg-python",
            "edge-tts",
            "pywin32",
        ] {
            if !loose_lines.iter().any(|p| p.eq_ignore_ascii_case(extra)) {
                loose_lines.push(extra.to_string());
            }
        }
        let _ = fs::write(&loose_req_path, loose_lines.join("\n"));
    }

    let target_req = if loose_req_path.exists() {
        "requirements_loose.txt"
    } else {
        "requirements.txt"
    };

    let mut clean_ff = Command::new(&py);
    configure_background_cmd(&mut clean_ff);
    let _ = clean_ff
        .current_dir(engine_dir)
        .args(["-m", "pip", "uninstall", "-y", "ffmpeg"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let mut pip_cmd = Command::new(&py);
    configure_background_cmd(&mut pip_cmd);
    if let Ok(mut child) = pip_cmd
        .current_dir(engine_dir)
        .args(["-m", "pip", "install", "--prefer-binary", "-r", target_req])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines().flatten() {
                let _ = tx.send(WorkerEvent::Log(format!("  [pip] {}", line)));
            }
        }
        if let Some(stderr) = child.stderr.take() {
            for line in BufReader::new(stderr).lines().flatten() {
                if !line.trim().is_empty() {
                    let _ = tx.send(WorkerEvent::Log(format!("  [pip] {}", line)));
                }
            }
        }
        let _ = child.wait();
    }

    let _ = tx.send(WorkerEvent::Progress(
        0.90,
        "Compilation des fichiers d'interface Qt (main_ui.py & resources_rc.py)...".into(),
    ));
    compile_lunii_qt_ui_and_resources(engine_dir, tx);

    let _ = ensure_bridge_script(engine_dir);
    let _ = tx.send(WorkerEvent::Log(
        "✅ Installation de Lunii.QT terminée avec succès !".into(),
    ));
    run_lunii_qt_bridge_cmd(engine_dir, &["status"], tx);
}

fn install_or_update_lunii_qt(engine_dir: PathBuf, tx: Sender<WorkerEvent>) {
    thread::spawn(move || {
        install_or_update_lunii_qt_blocking(&engine_dir, &tx);
        let _ = tx.send(WorkerEvent::DepsStatusUpdated(detect_deps_status(&engine_dir)));
        let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
        let _ = tx.send(WorkerEvent::Finished);
    });
}

fn run_lunii_qt_bridge_cmd(engine_dir: &Path, args: &[&str], tx: &Sender<WorkerEvent>) {
    if !engine_dir.join("lunii-qt.py").exists() {
        let _ = tx.send(WorkerEvent::Log(
            "⚠️ Le moteur Lunii.QT n'est pas encore installé (clique sur 'Installer Lunii.QT').".into(),
        ));
        return;
    }

    let Ok(script_path) = ensure_bridge_script(engine_dir) else { return };
    let py = get_venv_python(engine_dir);

    let mut cmd = Command::new(&py);
    configure_background_cmd(&mut cmd);
    cmd.env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8");
    let ffmpeg_bin = get_ffmpeg_bin();
    if let Some(ff_parent) = ffmpeg_bin.parent().filter(|p| !p.as_os_str().is_empty() && p.exists())
    {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let cur_path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}{}{}", ff_parent.display(), sep, cur_path));
    }
    cmd.arg("-u")
        .current_dir(engine_dir)
        .arg(&script_path)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(WorkerEvent::Log(format!("❌ Impossible de lancer Python : {}", e)));
            return;
        }
    };

    let stderr_handle = child.stderr.take().map(|stderr| {
        thread::spawn(move || {
            let mut buf = String::new();
            for line in BufReader::new(stderr).lines().flatten() {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
            }
            buf
        })
    });

    let mut last_status: Option<DeviceStatus> = None;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().flatten() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("PROGRESS|") {
                let mut parts = rest.splitn(3, '|');
                let cur = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
                let tot = parts.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0).max(1.0);
                let label = parts.next().unwrap_or("Transfert USB");
                let pct = (cur / tot).clamp(0.0, 1.0);
                let _ = tx.send(WorkerEvent::Progress(
                    0.05 + 0.90 * pct,
                    format!("{} — {:.0}%", label, pct * 100.0),
                ));
            } else if let Some(msg) = trimmed.strip_prefix("LOG|") {
                if !msg.trim().is_empty() {
                    let _ = tx.send(WorkerEvent::Log(format!("  [Lunii.QT] {}", msg.trim())));
                }
            } else if trimmed.starts_with('{') {
                if let Ok(status) = serde_json::from_str::<DeviceStatus>(trimmed) {
                    last_status = Some(status);
                }
            }
        }
    }

    let _ = child.wait();
    let stderr_text = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if let Some(status) = last_status {
        if !status.message.is_empty() {
            let _ = tx.send(WorkerEvent::Log(format!("🎧 {}", status.message)));
        }
        if !status.error.is_empty() {
            let _ = tx.send(WorkerEvent::Log(format!("⚠️ {}", status.error)));
        }
        if args.first() == Some(&"status") {
            let _ = tx.send(WorkerEvent::DeviceStatusUpdated(status));
        } else {
            run_lunii_qt_bridge_cmd(engine_dir, &["status"], tx);
        }
        return;
    }

    if !stderr_text.trim().is_empty() {
        let _ = tx.send(WorkerEvent::Log(format!(
            "⚠️ Sortie Lunii.QT : {}",
            stderr_text.trim()
        )));
    }
}

fn custom_story_titles_path(app_root: &Path) -> PathBuf {
    app_root.join("story_titles.json")
}

fn load_custom_story_titles(app_root: &Path) -> BTreeMap<String, String> {
    let path = custom_story_titles_path(app_root);
    let Ok(content) = fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Ok(raw) = serde_json::from_str::<BTreeMap<String, String>>(&content) else {
        return BTreeMap::new();
    };
    raw.into_iter()
        .filter_map(|(k, v)| {
            let clean_v = v.trim().to_string();
            if clean_v.is_empty() {
                None
            } else {
                Some((k.trim().to_lowercase(), clean_v))
            }
        })
        .collect()
}

fn save_custom_story_titles(app_root: &Path, map: &BTreeMap<String, String>) -> Result<()> {
    let path = custom_story_titles_path(app_root);
    let json = serde_json::to_string_pretty(map)?;
    fs::write(path, json)?;
    Ok(())
}

fn normalize_pack_title_key(s: &str) -> String {
    podcast_rss::fold_french_accents(s)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn load_existing_flam_uuid(
    input_dir: &Path,
    output_pk: &Path,
    pack_title: &str,
    search_dirs: &[&Path],
) -> Option<(Uuid, String)> {
    let sidecar = input_dir.join(".flam_pack_uuid");
    if let Ok(raw) = fs::read_to_string(&sidecar) {
        if let Ok(u) = Uuid::parse_str(raw.trim()) {
            return Some((u, "fichier .flam_pack_uuid".to_string()));
        }
    }

    if output_pk.exists() {
        if let Some((u_str, _)) = read_plain_pk_uuid_and_title(output_pk) {
            if let Ok(u) = Uuid::parse_str(&u_str) {
                let src = output_pk
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "pack existant".to_string());
                return Some((u, src));
            }
        }
    }

    let wanted = normalize_pack_title_key(pack_title);
    if wanted.is_empty() {
        return None;
    }

    let mut seen_dirs = HashSet::new();
    for dir in search_dirs {
        if !seen_dirs.insert(dir.to_path_buf()) {
            continue;
        }
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if !name.to_lowercase().ends_with(".plain.pk") {
                continue;
            }
            if let Some((u_str, title)) = read_plain_pk_uuid_and_title(&p) {
                if normalize_pack_title_key(&title) == wanted {
                    if let Ok(u) = Uuid::parse_str(&u_str) {
                        return Some((u, name));
                    }
                }
            }
        }
    }

    None
}

fn resolve_or_create_flam_uuid(
    input_dir: &Path,
    output_pk: &Path,
    pack_title: &str,
    search_dirs: &[&Path],
    tx: &Sender<WorkerEvent>,
) -> Uuid {
    let sidecar = input_dir.join(".flam_pack_uuid");
    let (uuid, msg) = if let Some((existing, source)) =
        load_existing_flam_uuid(input_dir, output_pk, pack_title, search_dirs)
    {
        (
            existing,
            format!(
                "🔑 ID stable FLAM conservé ({}) depuis {}",
                existing, source
            ),
        )
    } else {
        let created = Uuid::new_v4();
        (
            created,
            format!(
                "🔑 Nouvel ID stable FLAM créé ({}) — les futures mises à jour seront incrémentales",
                created
            ),
        )
    };
    if input_dir.exists() {
        let _ = fs::write(&sidecar, uuid.to_string());
    }
    let _ = tx.send(WorkerEvent::Log(msg));
    uuid
}

fn load_flam_story_cover_from_device(mount: &str, uuid: &str) -> Option<egui::ColorImage> {
    let mount_path = Path::new(mount);
    let uuid_lc = uuid.trim().to_lowercase();
    let img_dirs = [
        mount_path.join("str").join(&uuid_lc).join("img"),
        mount_path.join("str.hidden").join(&uuid_lc).join("img"),
    ];

    for img_dir in &img_dirs {
        if !img_dir.is_dir() {
            continue;
        }
        let mut candidates = Vec::new();
        for fixed in ["thumbnail.lif", "cover.lif"] {
            let p = img_dir.join(fixed);
            if p.is_file() {
                candidates.push(p);
            }
        }
        if let Ok(rd) = fs::read_dir(img_dir) {
            for entry in rd.filter_map(|e| e.ok()) {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let name = p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase();
                if name.ends_with(".lif")
                    && (name.contains("thumb")
                        || name.contains("cover")
                        || name.contains("title")
                        || name.contains("panorama"))
                    && !candidates.contains(&p)
                {
                    candidates.push(p);
                }
            }
        }
        for path in candidates {
            if let Ok(bytes) = fs::read(&path) {
                if let Ok((w, h, rgba)) = lif::decode_lif(&bytes) {
                    if w > 0 && h > 0 && rgba.len() == (w as usize) * (h as usize) * 4 {
                        return Some(egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            &rgba,
                        ));
                    }
                }
            }
        }
    }
    None
}

fn load_local_folder_cover_image(
    input_dir: &Path,
    folder_display_name: &str,
) -> Option<egui::ColorImage> {
    let wanted = normalize_pack_title_key(folder_display_name);
    let mut matched_img = None;
    if let Ok(rd) = fs::read_dir(input_dir) {
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if name == folder_display_name
                || (!wanted.is_empty() && normalize_pack_title_key(&name) == wanted)
            {
                matched_img = load_local_cover_image(&p);
                if matched_img.is_some() {
                    break;
                }
            }
        }
    }
    let img = matched_img.or_else(|| load_local_cover_image(input_dir))?;
    let resized = img
        .resize_to_fill(168, 210, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    Some(egui::ColorImage::from_rgb([168, 210], resized.as_raw()))
}

fn read_plain_pk_uuid_and_title(path: &Path) -> Option<(String, String)> {
    let file = File::open(path).ok()?;
    let mut ar = ZipArchive::new(file).ok()?;

    let mut uuid_bytes = Vec::new();
    ar.by_name("uuid.bin")
        .ok()?
        .read_to_end(&mut uuid_bytes)
        .ok()?;
    let uuid = Uuid::from_slice(&uuid_bytes).ok()?;

    let mut info_plain = String::new();
    ar.by_name("info.plain")
        .ok()?
        .read_to_string(&mut info_plain)
        .ok()?;
    let title = info_plain
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())?
        .to_string();

    Some((uuid.to_string().to_lowercase(), title))
}

fn backfill_titles_from_local_packs(dirs: &[&Path], titles: &mut BTreeMap<String, String>) -> bool {
    let mut changed = false;
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if name.ends_with(".plain.pk") {
                if let Some((u, t)) = read_plain_pk_uuid_and_title(&p) {
                    if !titles.contains_key(&u) {
                        titles.insert(u, t);
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

// ============================================================================
// 5. Interface Graphique Unifiée (egui / eframe)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    PodcastRss,
    Creator,
    InteractiveCreator,
    SyncAndLuniiQt,
    Settings,
}

struct LuniiStudioApp {
    active_tab: ActiveTab,
    theme: AppTheme,
    show_logs: bool,
    cover_preview_tex: Option<egui::TextureHandle>,
    cover_preview_dir: Option<PathBuf>,
    app_root: PathBuf,
    gemini_cfg: GeminiConfig,
    show_api_key: bool,
    use_gemini_images_in_mp3_tab: bool,

    mp3_target_format: TargetFormat,
    pack_custom_title: String,
    input_dir: PathBuf,
    output_zip: PathBuf,
    trim_intro: bool,
    ref_file: Option<PathBuf>,
    ref_start: f64,
    trim_outro: bool,
    outro_sec: f64,
    boost_db: f64,
    selected_voice: TtsVoice,
    ai_folder_images: bool,
    ai_story_images: bool,
    tree_preview: Vec<String>,

    // Onglet Histoire Interactive IA (FLAM & Lunii)
    story_target_format: TargetFormat,
    story_prompt: String,
    story_age_group: String,
    story_num_quests: usize,
    story_target_scenes: usize,
    story_image_mode: InteractiveImageMode,
    story_ai_choice_images: bool,
    story_output_zip: PathBuf,
    current_blueprint: Option<StoryBlueprint>,
    current_report: Option<ValidationReport>,
    simulator: StorySimulator,

    // Onglet Podcasts RSS Enfants
    rss_url_input: String,
    rss_search_query: String,
    rss_search_results: Vec<podcast_rss::PodcastSearchResult>,
    rss_current_feed: Option<podcast_rss::PodcastFeed>,
    rss_episode_filter: String,
    rss_group_by_theme: bool,
    theme_list_input: String,
    rss_download_base_dir: PathBuf,
    rss_last_downloaded_dir: Option<(PathBuf, String)>,

    engine_dir: PathBuf,
    device_status: DeviceStatus,
    deps_status: DepsStatus,
    deps_checked: bool,
    dismiss_deps_banner: bool,
    custom_story_titles: BTreeMap<String, String>,
    story_title_drafts: HashMap<String, String>,
    flam_story_textures: HashMap<String, Option<egui::TextureHandle>>,
    local_card_textures: HashMap<String, Option<egui::TextureHandle>>,
    preview_show_device: bool,
    preview_focus_idx: usize,
    known_pack_uuid: Option<String>,
    last_created_zip: Option<PathBuf>,

    is_busy: bool,
    progress: f32,
    progress_label: String,
    logs: Vec<String>,

    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
}

impl LuniiStudioApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let initial_theme = AppTheme::Dark;
        ui_theme::install_clean_fonts(&cc.egui_ctx);
        ui_theme::apply_theme(&cc.egui_ctx, initial_theme);

        let (tx, rx) = mpsc::channel();
        let exe_dir = get_exe_dir();
        let app_root = get_app_root_dir();
        let engine_dir = if exe_dir.join("lunii_qt_engine").exists() {
            exe_dir.join("lunii_qt_engine")
        } else {
            app_root.join("lunii_qt_engine")
        };
        let gemini_cfg = GeminiConfig::load(&app_root);
        let mut custom_story_titles = load_custom_story_titles(&app_root);
        if backfill_titles_from_local_packs(&[&app_root, &exe_dir], &mut custom_story_titles) {
            let _ = save_custom_story_titles(&app_root, &custom_story_titles);
        }

        let default_existing = app_root.join("Conte-moi l'aventure");
        let (default_title, default_input, default_out) = if default_existing.exists() {
            (
                "Conte-moi l'aventure".to_string(),
                default_existing,
                app_root.join("Conte-moi-l-aventure.plain.pk"),
            )
        } else {
            (
                "Mon Pack Histoires".to_string(),
                app_root.join("Podcasts"),
                app_root.join("Mon-Pack-Histoires.plain.pk"),
            )
        };

        let mut app = Self {
            active_tab: ActiveTab::Creator,
            theme: initial_theme,
            show_logs: false,
            cover_preview_tex: None,
            cover_preview_dir: None,
            gemini_cfg,
            show_api_key: false,
            use_gemini_images_in_mp3_tab: true,

            mp3_target_format: TargetFormat::FlamNative,
            pack_custom_title: default_title,
            input_dir: default_input,
            output_zip: default_out,
            trim_intro: false,
            ref_file: None,
            ref_start: 53.0,
            trim_outro: false,
            outro_sec: 65.0,
            boost_db: 5.0,
            selected_voice: TtsVoice::EloiseChild,
            ai_folder_images: true,
            ai_story_images: false,
            tree_preview: Vec::new(),

            story_target_format: TargetFormat::FlamNative,
            story_prompt: "Une jeune exploratrice découvre une île flottante peuplée de bébés dragons. Elle doit retrouver la boussole du vent et la graine d'étoile pour rallumer le grand arbre-phare avant la nuit.".to_string(),
            story_age_group: "7-10 ans".to_string(),
            story_num_quests: 2,
            story_target_scenes: 9,
            story_image_mode: InteractiveImageMode::Gemini,
            story_ai_choice_images: false,
            story_output_zip: app_root.join("Histoire-Interactive-FLAM.plain.pk"),
            current_blueprint: None,
            current_report: None,
            simulator: StorySimulator::default(),

            rss_url_input: String::new(),
            rss_search_query: String::new(),
            rss_search_results: Vec::new(),
            rss_current_feed: None,
            rss_episode_filter: String::new(),
            rss_group_by_theme: false,
            theme_list_input: podcast_rss::DEFAULT_THEMES_STR.to_string(),
            rss_download_base_dir: app_root.join("Podcasts"),
            rss_last_downloaded_dir: None,
            app_root,

            engine_dir: engine_dir.clone(),
            device_status: DeviceStatus::default(),
            deps_status: DepsStatus::default(),
            deps_checked: false,
            dismiss_deps_banner: false,
            custom_story_titles,
            story_title_drafts: HashMap::new(),
            flam_story_textures: HashMap::new(),
            local_card_textures: HashMap::new(),
            preview_show_device: false,
            preview_focus_idx: 0,
            known_pack_uuid: None,
            last_created_zip: None,

            is_busy: false,
            progress: 0.0,
            progress_label: "Prêt".into(),
            logs: vec![
                "✨ Bienvenue dans Lunii & FLAM Studio !".into(),
                "🔥 Moteur natif FLAM couleur (.plain.pk) et Lunii STUdio (.zip) prêts.".into(),
            ],
            tx: tx.clone(),
            rx,
        };
        app.refresh_tree_preview();
        let bg_engine = engine_dir;
        let bg_tx = tx;
        thread::spawn(move || {
            let status = detect_deps_status(&bg_engine);
            let _ = bg_tx.send(WorkerEvent::DepsStatusUpdated(status));
        });
        app
    }

    fn ensure_cover_preview(&mut self, ctx: &egui::Context) {
        if self.cover_preview_dir.as_deref() == Some(self.input_dir.as_path()) {
            return;
        }
        self.cover_preview_dir = Some(self.input_dir.clone());
        self.cover_preview_tex = load_local_cover_image(&self.input_dir).map(|img| {
            let resized = img
                .resize_to_fill(320, 212, image::imageops::FilterType::Lanczos3)
                .to_rgb8();
            let color_img = egui::ColorImage::from_rgb([320, 212], resized.as_raw());
            ctx.load_texture("flam_cover_preview", color_img, egui::TextureOptions::LINEAR)
        });
    }

    fn refresh_known_pack_uuid(&mut self) {
        let exe_dir = get_exe_dir();
        let mut search_dirs: Vec<&Path> = Vec::new();
        if let Some(parent) = self.output_zip.parent() {
            search_dirs.push(parent);
        }
        search_dirs.push(&self.app_root);
        search_dirs.push(&exe_dir);
        self.known_pack_uuid = load_existing_flam_uuid(
            &self.input_dir,
            &self.output_zip,
            &self.pack_custom_title,
            &search_dirs,
        )
        .map(|(u, _)| u.to_string().to_lowercase());
    }

    fn get_or_load_flam_story_tex(
        &mut self,
        ctx: &egui::Context,
        uuid: &str,
    ) -> Option<egui::TextureId> {
        if !self.device_status.connected || self.device_status.mount.is_empty() {
            return None;
        }
        let key = uuid.trim().to_lowercase();
        if !self.flam_story_textures.contains_key(&key) {
            let tex = load_flam_story_cover_from_device(&self.device_status.mount, &key).map(
                |img| {
                    ctx.load_texture(
                        format!("flam_story_cov_{}", key),
                        img,
                        egui::TextureOptions::LINEAR,
                    )
                },
            );
            self.flam_story_textures.insert(key.clone(), tex);
        }
        self.flam_story_textures
            .get(&key)
            .and_then(|o| o.as_ref().map(|t| t.id()))
    }

    fn get_or_load_local_card_tex(
        &mut self,
        ctx: &egui::Context,
        folder_name: &str,
    ) -> Option<egui::TextureId> {
        let key = format!("{}|{}", self.input_dir.display(), folder_name);
        if !self.local_card_textures.contains_key(&key) {
            let tex = load_local_folder_cover_image(&self.input_dir, folder_name).map(|img| {
                ctx.load_texture(
                    format!("local_card_cov_{}", key),
                    img,
                    egui::TextureOptions::LINEAR,
                )
            });
            self.local_card_textures.insert(key.clone(), tex);
        }
        self.local_card_textures
            .get(&key)
            .and_then(|o| o.as_ref().map(|t| t.id()))
    }

    fn refresh_tree_preview(&mut self) {
        let mut preview = Vec::new();
        if self.input_dir.exists() {
            build_tree_preview(&self.input_dir, 0, &mut preview);
        }
        self.tree_preview = preview;
        self.cover_preview_dir = None;
        self.local_card_textures.clear();
        self.preview_focus_idx = 0;
        self.refresh_known_pack_uuid();
    }

    fn start_build(&mut self, auto_sync: bool) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.progress = 0.02;
        self.progress_label = "Nettoyage des titres et création du pack...".into();

        let cfg = BuildConfig {
            target_format: self.mp3_target_format,
            pack_title: self.pack_custom_title.clone(),
            input_dir: self.input_dir.clone(),
            output_zip: self.output_zip.clone(),
            trim_intro: self.trim_intro,
            ref_file: self.ref_file.clone(),
            ref_start: self.ref_start,
            trim_outro: self.trim_outro,
            outro_sec: self.outro_sec,
            boost_db: self.boost_db,
            voice: self.selected_voice,
            ai_folder_images: self.ai_folder_images,
            ai_story_images: self.ai_story_images,
            use_gemini_images: self.use_gemini_images_in_mp3_tab,
            gemini_api_key: self.gemini_cfg.api_key.clone(),
            gemini_image_model: self.gemini_cfg.image_model.clone(),
            auto_sync_after_build: auto_sync,
        };
        let engine_dir = self.engine_dir.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            run_pack_build_pipeline(cfg, engine_dir, tx);
        });
    }

    fn preview_selected_voice(&mut self) {
        let voice = self.selected_voice;
        let engine_dir = self.engine_dir.clone();
        let tx = self.tx.clone();
        let pack_title = if self.pack_custom_title.trim().is_empty() {
            "Conte-moi l'aventure".to_string()
        } else {
            self.pack_custom_title.trim().to_string()
        };

        thread::spawn(move || {
            if voice.edge_voice_id().is_some() {
                ensure_edge_tts_installed(&engine_dir, &tx);
            }
            let client = Client::new();
            let sample_path = std::env::temp_dir().join("lunii_voice_preview.mp3");
            let sample_text = format!("{} : Hansel et Gretel.", pack_title);
            let _ = tx.send(WorkerEvent::Log(format!(
                "🔊 Génération d'un aperçu vocal ({})...",
                voice.label()
            )));
            match synthesize_raw_tts_to_file(&sample_text, voice, &engine_dir, &client, &sample_path) {
                Ok(()) => {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "🎵 Aperçu prêt : ouverture de {:?}",
                        sample_path
                    )));
                    #[cfg(windows)]
                    {
                        let mut cmd = Command::new("cmd");
                        configure_background_cmd(&mut cmd);
                        let _ = cmd
                            .args(["/C", "start", "", &sample_path.to_string_lossy()])
                            .spawn();
                    }
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "❌ Échec aperçu vocal : {}",
                        e
                    )));
                }
            }
        });
    }
}

impl eframe::App for LuniiStudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::Log(msg) => self.logs.push(msg),
                WorkerEvent::Progress(p, label) => {
                    self.progress = p;
                    self.progress_label = label;
                }
                WorkerEvent::TreePreviewUpdated(tree) => self.tree_preview = tree,
                WorkerEvent::PackCreated(path) => {
                    if let Some((u, title)) = read_plain_pk_uuid_and_title(&path) {
                        self.custom_story_titles.insert(u, title);
                        let _ = save_custom_story_titles(&self.app_root, &self.custom_story_titles);
                    }
                    self.last_created_zip = Some(path);
                    self.refresh_known_pack_uuid();
                }
                WorkerEvent::InteractiveStoryReady(bp, report) => {
                    self.simulator.start(&bp);
                    self.current_blueprint = Some(bp);
                    self.current_report = Some(report);
                }
                WorkerEvent::RssFeedLoaded(feed) => {
                    let is_anthology = feed.title.to_lowercase().contains("conte-moi");
                    self.rss_group_by_theme = is_anthology;
                    self.logs.push(format!(
                        "🎙️ Flux RSS chargé : \"{}\" ({} épisodes uniques)",
                        feed.title,
                        feed.episodes.len()
                    ));
                    self.rss_current_feed = Some(feed);
                }
                WorkerEvent::RssSearchResults(results) => {
                    self.logs.push(format!(
                        "🔍 {} podcast(s) trouvé(s) sur Apple Podcasts FR.",
                        results.len()
                    ));
                    self.rss_search_results = results;
                }
                WorkerEvent::RssDownloadCompleted {
                    dir,
                    title,
                    count,
                    open_in_creator,
                } => {
                    self.logs.push(format!(
                        "✅ {} épisode(s) téléchargé(s) dans {:?}",
                        count, dir
                    ));
                    self.rss_last_downloaded_dir = Some((dir.clone(), title.clone()));
                    if open_in_creator && count > 0 {
                        let is_cherie_fm = title.to_lowercase().contains("conte-moi");
                        self.trim_intro = is_cherie_fm;
                        self.trim_outro = is_cherie_fm;
                        self.outro_sec = 65.0;
                        self.ref_file = None;
                        if is_cherie_fm {
                            self.logs.push(
                                "🎙️ Réglage découpe Chérie FM activé (intro + fin ~65s).".into(),
                            );
                        } else {
                            self.logs.push(
                                "📻 Découpe pub désactivée pour ce podcast (audio intégral).".into(),
                            );
                        }
                        let slug = slugify_filename(&title);
                        self.pack_custom_title = title;
                        self.input_dir = dir;
                        self.output_zip = self
                            .app_root
                            .join(format!("{}.{}", slug, self.mp3_target_format.extension()));
                        self.refresh_tree_preview();
                        self.active_tab = ActiveTab::Creator;
                    }
                }
                WorkerEvent::DeviceStatusUpdated(mut st) => {
                    for s in &mut st.stories {
                        let key = s.uuid.to_lowercase();
                        let resolved = if let Some(saved) = self.custom_story_titles.get(&key) {
                            saved.clone()
                        } else if !s.name.starts_with("Unknown") {
                            s.name.clone()
                        } else {
                            String::new()
                        };
                        if !resolved.is_empty() {
                            s.name = resolved.clone();
                        }
                        self.story_title_drafts.insert(key, resolved);
                    }
                    self.flam_story_textures.clear();
                    self.preview_show_device = st.connected && !st.stories.is_empty();
                    if st.stories.is_empty() {
                        self.preview_focus_idx = 0;
                    } else if self.preview_focus_idx >= st.stories.len() {
                        self.preview_focus_idx = 0;
                    }
                    self.device_status = st;
                }
                WorkerEvent::DepsStatusUpdated(st) => {
                    self.deps_status = st;
                    self.deps_checked = true;
                }
                WorkerEvent::Finished => self.is_busy = false,
            }
        }

        if self.is_busy {
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        let pal = ui_theme::palette(self.theme);
        self.ensure_cover_preview(ctx);

        // Barre inférieure pleine largeur (DÉCLARÉE EN PREMIER pour ne jamais rogner la sidebar)
        egui::TopBottomPanel::bottom("bottom_bar")
            .resizable(self.show_logs)
            .frame(
                egui::Frame::none()
                    .fill(pal.sidebar_bg)
                    .stroke(egui::Stroke::new(1.0_f32, pal.card_stroke))
                    .inner_margin(egui::Margin::symmetric(14.0, 7.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let dot_col = if self.is_busy {
                        pal.accent
                    } else {
                        pal.success
                    };
                    ui.colored_label(dot_col, "●");
                    ui.label(
                        egui::RichText::new(&self.progress_label)
                            .small()
                            .color(pal.muted),
                    );
                    if self.is_busy || (self.progress > 0.0 && self.progress < 1.0) {
                        ui.add_space(6.0);
                        ui.add_sized(
                            [200.0, 8.0],
                            egui::ProgressBar::new(self.progress)
                                .animate(self.is_busy)
                                .fill(pal.accent),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let log_lbl = format!(
                            "≡  Journal d'activité ({})",
                            self.logs.len()
                        );
                        if ui.button(log_lbl).clicked() {
                            self.show_logs = !self.show_logs;
                        }
                    });
                });

                if self.show_logs {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Journal d'exécution")
                                .small()
                                .strong()
                                .color(pal.muted),
                        );
                        if ui.small_button("Effacer").clicked() {
                            self.logs.clear();
                        }
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("bottom_logs_scroll")
                        .max_height(150.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.logs {
                                ui.monospace(line);
                            }
                        });
                }
            });

        // Barre latérale fixe (Proposition A — Studio Sombre Pro)
        egui::SidePanel::left("sidebar_nav")
            .exact_width(228.0)
            .resizable(false)
            .frame(ui_theme::sidebar_frame(&pal))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui_theme::draw_brand_icon(ui, &pal);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("Lunii & FLAM")
                                .size(15.5)
                                .strong()
                                .color(pal.text),
                        );
                        ui.label(
                            egui::RichText::new(concat!("Studio • v", env!("CARGO_PKG_VERSION")))
                                .small()
                                .color(pal.muted),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(self.theme.icon())
                                    .min_size(egui::vec2(28.0, 26.0)),
                            )
                            .on_hover_text(self.theme.tooltip())
                            .clicked()
                        {
                            self.theme = self.theme.toggle();
                            ui_theme::apply_theme(ctx, self.theme);
                        }
                    });
                });

                ui.add_space(14.0);

                for (tab, icon_kind, label) in [
                    (ActiveTab::PodcastRss, 0u8, "Podcasts RSS"),
                    (ActiveTab::Creator, 1u8, "Atelier Packs"),
                    (ActiveTab::InteractiveCreator, 2u8, "Histoire IA"),
                    (ActiveTab::SyncAndLuniiQt, 3u8, "Ma FLAM USB"),
                    (ActiveTab::Settings, 4u8, "Paramètres"),
                ] {
                    if ui_theme::sidebar_nav_item(
                        ui,
                        self.active_tab == tab,
                        icon_kind,
                        label,
                        &pal,
                    )
                    .clicked()
                    {
                        self.active_tab = tab;
                    }
                    ui.add_space(4.0);
                }

                // Carte d'état permanente en bas de la barre latérale
                let source_installed = self.engine_dir.join("lunii-qt.py").exists();
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui_theme::card_frame(&pal).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                        if self.device_status.connected {
                            ui.horizontal(|ui| {
                                ui.colored_label(pal.success, "●");
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} connectée",
                                        self.device_status.model
                                    ))
                                    .strong()
                                    .color(pal.text),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .add_enabled(
                                                source_installed && !self.is_busy,
                                                egui::Button::new("↻").small(),
                                            )
                                            .on_hover_text("Actualiser l'état USB")
                                            .clicked()
                                        {
                                            self.is_busy = true;
                                            let eng = self.engine_dir.clone();
                                            let tx = self.tx.clone();
                                            thread::spawn(move || {
                                                run_lunii_qt_bridge_cmd(&eng, &["status"], &tx);
                                                let _ = tx.send(WorkerEvent::Finished);
                                            });
                                        }
                                    },
                                );
                            });
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} • {} histoires",
                                    self.device_status.mount,
                                    self.device_status.stories.len()
                                ))
                                .small()
                                .color(pal.muted),
                            );
                            if self.device_status.total_mb > 0 {
                                let free_gb = self.device_status.free_mb as f64 / 1024.0;
                                let total_gb = self.device_status.total_mb as f64 / 1024.0;
                                let used_ratio = ((self
                                    .device_status
                                    .total_mb
                                    .saturating_sub(self.device_status.free_mb))
                                    as f32
                                    / self.device_status.total_mb.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                ui.add_space(5.0);
                                ui.add(
                                    egui::ProgressBar::new(used_ratio)
                                        .desired_height(6.0)
                                        .fill(pal.accent2),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{:.2} Go libres / {:.2} Go",
                                        free_gb, total_gb
                                    ))
                                    .small()
                                    .color(pal.muted),
                                );
                            }
                        } else {
                            ui.horizontal(|ui| {
                                ui.colored_label(pal.muted, "○");
                                ui.label(
                                    egui::RichText::new("Aucune conteuse USB")
                                        .strong()
                                        .color(pal.text),
                                );
                            });
                            ui.add_space(5.0);
                            if source_installed {
                                if ui
                                    .add_enabled(
                                        !self.is_busy,
                                        egui::Button::new("Détecter FLAM / Lunii")
                                            .min_size(egui::vec2(ui.available_width(), 28.0)),
                                    )
                                    .clicked()
                                {
                                    self.is_busy = true;
                                    let eng = self.engine_dir.clone();
                                    let tx = self.tx.clone();
                                    thread::spawn(move || {
                                        run_lunii_qt_bridge_cmd(&eng, &["status"], &tx);
                                        let _ = tx.send(WorkerEvent::Finished);
                                    });
                                }
                            } else if ui
                                .add(
                                    egui::Button::new("Installer Lunii.QT")
                                        .min_size(egui::vec2(ui.available_width(), 28.0)),
                                )
                                .clicked()
                            {
                                self.active_tab = ActiveTab::SyncAndLuniiQt;
                            }
                        }
                        });
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(pal.bg)
                    .inner_margin(egui::Margin::same(20.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("central_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.deps_checked
                            && !self.dismiss_deps_banner
                            && !self.deps_status.all_ready()
                        {
                            let missing = self.deps_status.missing_names().join(", ");
                            egui::Frame::none()
                                .fill(pal.warning.linear_multiply(0.12))
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    pal.warning.linear_multiply(0.55),
                                ))
                                .rounding(egui::Rounding::same(10.0))
                                .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.colored_label(pal.warning, "⚠");
                                        ui.vertical(|ui| {
                                            ui.strong(format!(
                                                "Composants manquants détectés : {}",
                                                missing
                                            ));
                                            ui.label(
                                                egui::RichText::new(
                                                    "Requis pour la conversion audio, les voix et la synchro USB.",
                                                )
                                                .small()
                                                .color(pal.muted),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button("✕")
                                                    .on_hover_text("Masquer ce bandeau")
                                                    .clicked()
                                                {
                                                    self.dismiss_deps_banner = true;
                                                }
                                                if ui.button("Paramètres").clicked() {
                                                    self.active_tab = ActiveTab::Settings;
                                                }
                                                if ui
                                                    .add_enabled(
                                                        !self.is_busy,
                                                        ui_theme::primary_button(
                                                            "Tout installer en 1 clic",
                                                            &pal,
                                                        ),
                                                    )
                                                    .clicked()
                                                {
                                                    self.is_busy = true;
                                                    self.show_logs = true;
                                                    install_missing_deps_async(
                                                        self.engine_dir.clone(),
                                                        get_exe_dir(),
                                                        self.app_root.clone(),
                                                        self.deps_status.clone(),
                                                        self.tx.clone(),
                                                    );
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(12.0);
                        }
                        match self.active_tab {
                            ActiveTab::PodcastRss => self.render_podcast_rss_tab(ui, &pal),
                            ActiveTab::Creator => self.render_creator_tab(ui, &pal),
                            ActiveTab::InteractiveCreator => self.render_interactive_tab(ui, &pal),
                            ActiveTab::SyncAndLuniiQt => self.render_sync_tab(ui, &pal),
                            ActiveTab::Settings => self.render_settings_tab(ui, &pal),
                        }
                    });
            });
    }
}

impl LuniiStudioApp {
    fn render_creator_tab(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        // Calcule un résumé structuré des dossiers / fichiers depuis `tree_preview`
        let mut root_folders: Vec<(String, usize)> = Vec::new();
        let mut total_mp3 = 0usize;
        for line in &self.tree_preview {
            if line.contains("🎵") {
                total_mp3 += 1;
                if let Some(last) = root_folders.last_mut() {
                    last.1 += 1;
                }
            } else if !line.starts_with("  ") && line.contains("📂") {
                let clean = line.replace("📂", "").trim().to_string();
                if !clean.is_empty() {
                    root_folders.push((clean, 0));
                }
            }
        }
        let local_card_names: Vec<String> = if !root_folders.is_empty() {
            root_folders.iter().map(|(n, _)| n.clone()).collect()
        } else {
            self.tree_preview
                .iter()
                .filter(|l| !l.starts_with("  "))
                .map(|l| l.replace("📂", "").replace("🎵", "").trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };

        let ctx = ui.ctx().clone();
        let has_device_stories =
            self.device_status.connected && !self.device_status.stories.is_empty();
        let showing_device = self.preview_show_device && has_device_stories;
        let device_stories_count = self.device_status.stories.len();

        let sim_cards: Vec<(String, Option<egui::TextureId>, bool)> = if showing_device {
            let entries: Vec<(String, String, bool)> = self
                .device_status
                .stories
                .iter()
                .map(|s| {
                    let is_off = s.origin == "Officiel";
                    (s.uuid.clone(), s.name.clone(), is_off)
                })
                .collect();
            entries
                .into_iter()
                .map(|(u, name, is_off)| {
                    let tex = self.get_or_load_flam_story_tex(&ctx, &u);
                    (name, tex, is_off)
                })
                .collect()
        } else {
            local_card_names
                .into_iter()
                .map(|name| {
                    let tex = self.get_or_load_local_card_tex(&ctx, &name);
                    (name, tex, false)
                })
                .collect()
        };

        if sim_cards.is_empty() {
            self.preview_focus_idx = 0;
        } else if self.preview_focus_idx >= sim_cards.len() {
            self.preview_focus_idx = 0;
        }

        ui.columns(2, |cols| {
            // ── COLONNE GAUCHE : Titre, barre segmentée, cartes épurées, CTA ambre ──
            let title_display = if self.pack_custom_title.trim().is_empty() {
                "Mon Pack Histoires".to_string()
            } else {
                self.pack_custom_title.clone()
            };
            cols[0].label(
                egui::RichText::new(title_display)
                    .size(26.0)
                    .strong()
                    .color(pal.text),
            );
            cols[0].label(
                egui::RichText::new(
                    "Configurez votre pack d'histoires audio pour FLAM ou Ma Fabrique à Histoires.",
                )
                .color(pal.muted),
            );
            cols[0].add_space(12.0);

            let mut is_flam = self.mp3_target_format == TargetFormat::FlamNative;
            if ui_theme::segmented_format_bar(&mut cols[0], &mut is_flam, pal) {
                self.mp3_target_format = if is_flam {
                    TargetFormat::FlamNative
                } else {
                    TargetFormat::LuniiStudio
                };
                self.output_zip =
                    replace_pack_extension(&self.output_zip, self.mp3_target_format);
            }
            cols[0].add_space(12.0);

            // Carte 1 : Voix & Dossier source
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new("Voix & Personnage").small().color(pal.muted));
                ui.horizontal(|ui| {
                    let combo_w = (ui.available_width() - 118.0).clamp(150.0, 290.0);
                    egui::ComboBox::from_id_salt("voice_selector")
                        .selected_text(self.selected_voice.label())
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            for &v in TtsVoice::all() {
                                ui.selectable_value(&mut self.selected_voice, v, v.label());
                            }
                        });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Aperçu vocal").clicked() {
                            self.preview_selected_voice();
                        }
                    });
                });

                ui.add_space(8.0);
                ui.label(egui::RichText::new("Dossier source (MP3)").small().color(pal.muted));
                ui.horizontal(|ui| {
                    let mut s = self.input_dir.to_string_lossy().to_string();
                    let w = (ui.available_width() - 96.0).max(120.0);
                    if ui
                        .add_sized([w, 26.0], egui::TextEdit::singleline(&mut s))
                        .changed()
                    {
                        self.input_dir = PathBuf::from(s);
                        self.cover_preview_dir = None;
                    }
                    if ui.button("Parcourir...").clicked() {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            let folder_title = folder
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            self.pack_custom_title = folder_title.clone();
                            let slug = folder_title.replace(' ', "-");
                            self.output_zip = folder.with_file_name(format!(
                                "{}.{}",
                                slug,
                                self.mp3_target_format.extension()
                            ));
                            self.input_dir = folder;
                            self.refresh_tree_preview();
                        }
                    }
                });

                ui.add_space(4.0);
                egui::CollapsingHeader::new(
                    egui::RichText::new("Nom du pack & fichier de sortie").small().color(pal.muted),
                )
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("Nom affiché").small().color(pal.muted));
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.pack_custom_title)
                                .hint_text("Ex: Conte-moi l'aventure")
                                .desired_width(f32::INFINITY),
                        )
                        .changed()
                    {
                        self.refresh_known_pack_uuid();
                    }
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "Fichier de sortie (.{})",
                            self.mp3_target_format.extension()
                        ))
                        .small()
                        .color(pal.muted),
                    );
                    ui.horizontal(|ui| {
                        let mut s = self.output_zip.to_string_lossy().to_string();
                        if ui.text_edit_singleline(&mut s).changed() {
                            self.output_zip = PathBuf::from(s);
                            self.refresh_known_pack_uuid();
                        }
                        if ui.button("Choisir...").clicked() {
                            let dialog = match self.mp3_target_format {
                                TargetFormat::FlamNative => {
                                    rfd::FileDialog::new().add_filter("Pack natif FLAM", &["pk"])
                                }
                                TargetFormat::LuniiStudio => rfd::FileDialog::new()
                                    .add_filter("Archive Lunii STUdio", &["zip"]),
                            };
                            if let Some(file) = dialog.save_file() {
                                self.output_zip = file;
                            }
                        }
                    });
                });
            });

            cols[0].add_space(10.0);

            // Carte 2 : Découpe & Thèmes (fidèle à la maquette A)
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new("Découpe & Thèmes").size(15.0).strong().color(pal.text));
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    let is_cherie = self.trim_intro && self.trim_outro;
                    let is_clean = !self.trim_intro && !self.trim_outro;
                    let b_cherie = egui::Button::new(
                        egui::RichText::new("Preset Chérie FM").small().color(if is_cherie {
                            pal.accent2
                        } else {
                            pal.muted
                        }),
                    )
                    .fill(if is_cherie {
                        pal.accent2.linear_multiply(0.18)
                    } else {
                        pal.input_bg
                    })
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        if is_cherie { pal.accent2 } else { pal.card_stroke },
                    ))
                    .rounding(egui::Rounding::same(14.0));
                    if ui.add(b_cherie).clicked() {
                        self.trim_intro = true;
                        self.trim_outro = true;
                        self.outro_sec = 65.0;
                        self.ref_start = 53.0;
                    }

                    let b_clean = egui::Button::new(
                        egui::RichText::new("Sans découpe (France Inter)").small().color(
                            if is_clean { pal.accent2 } else { pal.muted },
                        ),
                    )
                    .fill(if is_clean {
                        pal.accent2.linear_multiply(0.18)
                    } else {
                        pal.input_bg
                    })
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        if is_clean { pal.accent2 } else { pal.card_stroke },
                    ))
                    .rounding(egui::Rounding::same(14.0));
                    if ui.add(b_clean).clicked() {
                        self.trim_intro = false;
                        self.trim_outro = false;
                        self.ref_file = None;
                    }
                });

                ui.add_space(8.0);
                // Puces des thèmes (visuelles comme sur la maquette 2)
                let parsed_themes = podcast_rss::parse_theme_list(&self.theme_list_input);
                ui.horizontal_wrapped(|ui| {
                    for (i, t) in parsed_themes.iter().take(6).enumerate() {
                        let short = t.split('&').next().unwrap_or(t).trim();
                        let col = if i == 0 { pal.accent } else { pal.accent2 };
                        ui_theme::tag_chip(ui, short, i < 2, col, pal);
                    }
                });

                ui.add_space(8.0);
                let cut_desc = if self.trim_intro || self.trim_outro {
                    format!("Découpe active (fin ~{:.0}s)", self.outro_sec)
                } else {
                    "Audio intégral (sans découpe)".to_string()
                };
                ui.label(
                    egui::RichText::new(format!(
                        "{}  •  Boost +{:.1} dB",
                        cut_desc, self.boost_db
                    ))
                    .small()
                    .color(pal.muted),
                );

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!self.is_busy, egui::Button::new("Trier & Renommer"))
                        .clicked()
                    {
                        self.is_busy = true;
                        self.progress = 0.2;
                        self.progress_label = "Tri et renommage des MP3...".into();
                        let dir = self.input_dir.clone();
                        let tx = self.tx.clone();
                        thread::spawn(move || {
                            if let Err(e) = auto_organize_and_clean_filenames(&dir, &tx) {
                                let _ = tx.send(WorkerEvent::Log(format!(
                                    "Erreur lors du tri/renommage : {}",
                                    e
                                )));
                            }
                            let mut preview = Vec::new();
                            if dir.exists() {
                                build_tree_preview(&dir, 0, &mut preview);
                            }
                            let _ = tx.send(WorkerEvent::TreePreviewUpdated(preview));
                            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
                            let _ = tx.send(WorkerEvent::Finished);
                        });
                    }
                    if ui
                        .add_enabled(!self.is_busy, egui::Button::new("Classer par thèmes (IA)"))
                        .clicked()
                    {
                        self.is_busy = true;
                        self.progress = 0.15;
                        self.progress_label = "Classement automatique par thèmes...".into();
                        let dir = self.input_dir.clone();
                        let themes = podcast_rss::parse_theme_list(&self.theme_list_input);
                        let gemini_cfg = self.gemini_cfg.clone();
                        let tx = self.tx.clone();
                        thread::spawn(move || {
                            if let Err(e) =
                                organize_local_folder_by_themes(&dir, &themes, &gemini_cfg, &tx)
                            {
                                let _ = tx.send(WorkerEvent::Log(format!(
                                    "Erreur classement thématique : {}",
                                    e
                                )));
                            }
                            let mut preview = Vec::new();
                            if dir.exists() {
                                build_tree_preview(&dir, 0, &mut preview);
                            }
                            let _ = tx.send(WorkerEvent::TreePreviewUpdated(preview));
                            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
                            let _ = tx.send(WorkerEvent::Finished);
                        });
                    }
                    if ui
                        .add_enabled(!self.is_busy, egui::Button::new("Vider cache"))
                        .clicked()
                    {
                        let cache = self.input_dir.join(".lunii_cache");
                        if cache.exists() {
                            let _ = fs::remove_dir_all(&cache);
                            self.logs.push("Cache .lunii_cache supprimé.".into());
                        }
                    }
                });

                ui.add_space(6.0);
                egui::CollapsingHeader::new(
                    egui::RichText::new("Réglages avancés (Étalon, Boost, Images IA, Thèmes)")
                        .small()
                        .color(pal.muted),
                )
                .default_open(false)
                .show(ui, |ui| {
                    ui.checkbox(&mut self.trim_intro, "Couper le jingle / pub de début");
                    if self.trim_intro {
                        ui.horizontal(|ui| {
                            ui.label("Étalon :");
                            let label = self
                                .ref_file
                                .as_ref()
                                .and_then(|p| p.file_name())
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "Silences autonomes".into());
                            ui.label(label);
                            if ui.button("Choisir...").clicked() {
                                if let Some(f) =
                                    rfd::FileDialog::new().add_filter("MP3", &["mp3"]).pick_file()
                                {
                                    self.ref_file = Some(f);
                                }
                            }
                            if self.ref_file.is_some() && ui.button("×").clicked() {
                                self.ref_file = None;
                            }
                        });
                        if self.ref_file.is_some() {
                            ui.horizontal(|ui| {
                                ui.label("Début histoire :");
                                ui.add(
                                    egui::Slider::new(&mut self.ref_start, 5.0..=90.0)
                                        .suffix(" s"),
                                );
                            });
                        }
                    }
                    ui.checkbox(&mut self.trim_outro, "Couper le générique / pub de fin");
                    if self.trim_outro {
                        ui.horizontal(|ui| {
                            ui.label("Durée fin :");
                            ui.add(
                                egui::Slider::new(&mut self.outro_sec, 10.0..=100.0).suffix(" s"),
                            );
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("Boost Audio :");
                        ui.add(egui::Slider::new(&mut self.boost_db, 0.0..=10.0).suffix(" dB"));
                    });
                    ui.separator();
                    ui.checkbox(&mut self.ai_folder_images, "Images IA pour chaque dossier / saison");
                    ui.checkbox(&mut self.ai_story_images, "Images IA pour chaque épisode");
                    ui.checkbox(
                        &mut self.use_gemini_images_in_mp3_tab,
                        "Utiliser Gemini Images (sinon Pollinations)",
                    );
                    if self.use_gemini_images_in_mp3_tab
                        && self.gemini_cfg.api_key.trim().is_empty()
                    {
                        ui.horizontal(|ui| {
                            ui.colored_label(pal.warning, "Clé Gemini non configurée.");
                            if ui.button("Paramètres").clicked() {
                                self.active_tab = ActiveTab::Settings;
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("Thèmes :");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.theme_list_input)
                                .desired_width(240.0),
                        );
                        if ui.button("↻").on_hover_text("Thèmes par défaut").clicked() {
                            self.theme_list_input = podcast_rss::DEFAULT_THEMES_STR.to_string();
                        }
                    });
                });
            });

            if is_flam {
                if let Some(ref u) = self.known_pack_uuid {
                    let short_id = if u.len() >= 8 { &u[..8] } else { u.as_str() };
                    cols[0].add_space(6.0);
                    cols[0].label(
                        egui::RichText::new(format!(
                            "🔑 ID stable : {} — Mise à jour incrémentale prête (progression [Lu] conservée)",
                            short_id
                        ))
                        .small()
                        .color(pal.success),
                    );
                }
            }

            let is_update_on_flam = is_flam
                && self.device_status.connected
                && self
                    .known_pack_uuid
                    .as_deref()
                    .map(|u| {
                        self.device_status
                            .stories
                            .iter()
                            .any(|s| s.uuid.eq_ignore_ascii_case(u))
                    })
                    .unwrap_or(false);

            cols[0].add_space(10.0);
            let cta_label = if is_update_on_flam {
                "⚡   Mettre à jour sur FLAM (incrémental)"
            } else if is_flam {
                "↓   Générer & Envoyer sur FLAM"
            } else {
                "↓   Générer & Envoyer sur Lunii"
            };
            if cols[0]
                .add_enabled(
                    !self.is_busy,
                    ui_theme::primary_button(cta_label, pal)
                        .min_size(egui::vec2(cols[0].available_width(), 44.0)),
                )
                .clicked()
            {
                self.start_build(true);
            }
            cols[0].add_space(6.0);
            let gen_label = format!("Générer uniquement (.{})", self.mp3_target_format.extension());
            if cols[0]
                .add_enabled(
                    !self.is_busy,
                    egui::Button::new(gen_label)
                        .min_size(egui::vec2(cols[0].available_width(), 32.0)),
                )
                .clicked()
            {
                self.start_build(false);
            }

            // ── COLONNE DROITE : Cadre matériel FLAM + Liste des thèmes/compteurs ──
            cols[1].label(
                egui::RichText::new("Aperçu de l'appareil & Contenu")
                    .size(16.5)
                    .strong()
                    .color(pal.text),
            );
            cols[1].add_space(10.0);

            ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    // Cadre console FLAM réaliste
                    let bezel_size = egui::vec2(316.0, 214.0);
                    let (bezel, _) = ui.allocate_exact_size(bezel_size, egui::Sense::hover());
                    let painter = ui.painter_at(bezel);
                    painter.rect_filled(
                        bezel,
                        egui::Rounding::same(22.0),
                        egui::Color32::from_rgb(0x0B, 0x0F, 0x1A),
                    );
                    painter.rect_stroke(
                        bezel,
                        egui::Rounding::same(22.0),
                        egui::Stroke::new(3.0_f32, egui::Color32::from_rgb(0x2D, 0x37, 0x48)),
                    );

                    let screen = bezel.shrink(12.0);
                    painter.rect_filled(
                        screen,
                        egui::Rounding::same(12.0),
                        egui::Color32::from_rgb(0x0F, 0x17, 0x2A),
                    );
                    if !showing_device {
                        if let Some(ref tex) = self.cover_preview_tex {
                            painter.image(
                                tex.id(),
                                screen,
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                egui::Color32::WHITE,
                            );
                            painter.rect_filled(
                                screen,
                                egui::Rounding::same(12.0),
                                egui::Color32::from_black_alpha(150),
                            );
                        }
                    } else if let Some((_, Some(focus_tex), _)) =
                        sim_cards.get(self.preview_focus_idx)
                    {
                        painter.image(
                            *focus_tex,
                            screen,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::from_white_alpha(70),
                        );
                        painter.rect_filled(
                            screen,
                            egui::Rounding::same(12.0),
                            egui::Color32::from_black_alpha(170),
                        );
                    }

                    // Entête style lecteur FLAM
                    let screen_hdr = if showing_device {
                        format!("<  Ma FLAM ({} histoires)", device_stories_count)
                    } else if is_flam {
                        "<  FLAM Couleur".to_string()
                    } else {
                        "<  Lunii STUdio".to_string()
                    };
                    painter.text(
                        egui::pos2(screen.left() + 14.0, screen.top() + 18.0),
                        egui::Align2::LEFT_CENTER,
                        screen_hdr,
                        egui::FontId::proportional(13.0),
                        egui::Color32::WHITE,
                    );

                    // Fenêtre glissante de 3 cartes centrée/alignée sur preview_focus_idx
                    let card_tones = [
                        egui::Color32::from_rgb(0x3B, 0x4D, 0x7A),
                        egui::Color32::from_rgb(0x26, 0x4C, 0x5B),
                        egui::Color32::from_rgb(0x24, 0x3E, 0x3B),
                    ];
                    let card_w = 84.0;
                    let card_h = 132.0;
                    let gap = 9.0;
                    let win_start = if sim_cards.len() <= 3 {
                        0
                    } else if self.preview_focus_idx == 0 {
                        0
                    } else if self.preview_focus_idx + 1 >= sim_cards.len() {
                        sim_cards.len() - 3
                    } else {
                        self.preview_focus_idx - 1
                    };

                    for i in 0..3 {
                        let real_idx = win_start + i;
                        let cx = screen.left() + 12.0 + i as f32 * (card_w + gap);
                        let cy = screen.top() + 38.0;
                        let crect =
                            egui::Rect::from_min_size(egui::pos2(cx, cy), egui::vec2(card_w, card_h));
                        painter.rect_filled(crect, egui::Rounding::same(9.0), card_tones[i]);

                        if let Some((txt, tex_opt, is_official)) = sim_cards.get(real_idx) {
                            let resp = ui.interact(
                                crect,
                                ui.id().with(("flam_sim_card", i)),
                                egui::Sense::click(),
                            );
                            if resp.clicked() {
                                self.preview_focus_idx = real_idx;
                            }
                            if let Some(tid) = tex_opt {
                                painter.image(
                                    *tid,
                                    crect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                            }
                            if *is_official {
                                let badge_rect = egui::Rect::from_min_size(
                                    egui::pos2(crect.left() + 5.0, crect.top() + 5.0),
                                    egui::vec2(46.0, 15.0),
                                );
                                painter.rect_filled(
                                    badge_rect,
                                    egui::Rounding::same(5.0),
                                    pal.accent2.linear_multiply(0.92),
                                );
                                painter.text(
                                    badge_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "Officiel",
                                    egui::FontId::proportional(9.5),
                                    egui::Color32::from_rgb(0x0B, 0x12, 0x20),
                                );
                            }
                            // Bandeau sombre en bas de la carte
                            let cap = egui::Rect::from_min_max(
                                egui::pos2(crect.left(), crect.bottom() - 38.0),
                                crect.right_bottom(),
                            );
                            painter.rect_filled(
                                cap,
                                egui::Rounding::same(7.0),
                                egui::Color32::from_black_alpha(195),
                            );
                            let short: String = if txt.chars().count() > 14 {
                                format!("{}…", txt.chars().take(13).collect::<String>())
                            } else {
                                txt.clone()
                            };
                            painter.text(
                                cap.center(),
                                egui::Align2::CENTER_CENTER,
                                short,
                                egui::FontId::proportional(10.5),
                                egui::Color32::WHITE,
                            );
                            if real_idx == self.preview_focus_idx {
                                painter.rect_stroke(
                                    crect,
                                    egui::Rounding::same(9.0),
                                    egui::Stroke::new(2.2_f32, pal.accent),
                                );
                            } else {
                                painter.rect_stroke(
                                    crect,
                                    egui::Rounding::same(9.0),
                                    egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(70)),
                                );
                            }
                        } else {
                            painter.rect_stroke(
                                crect,
                                egui::Rounding::same(9.0),
                                egui::Stroke::new(1.0_f32, egui::Color32::from_white_alpha(30)),
                            );
                        }
                    }

                    ui.add_space(8.0);
                    if has_device_stories {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(
                                    showing_device,
                                    format!("Ma FLAM ({})", device_stories_count),
                                )
                                .clicked()
                            {
                                self.preview_show_device = true;
                                self.preview_focus_idx = 0;
                            }
                            if ui.selectable_label(!showing_device, "Pack local").clicked() {
                                self.preview_show_device = false;
                                self.preview_focus_idx = 0;
                            }
                        });
                        ui.add_space(4.0);
                    }
                    if sim_cards.len() > 1 {
                        ui.horizontal(|ui| {
                            if ui.small_button("◀").clicked() {
                                self.preview_focus_idx = if self.preview_focus_idx == 0 {
                                    sim_cards.len() - 1
                                } else {
                                    self.preview_focus_idx - 1
                                };
                            }
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} / {}",
                                    self.preview_focus_idx + 1,
                                    sim_cards.len()
                                ))
                                .small()
                                .color(pal.muted),
                            );
                            if ui.small_button("▶").clicked() {
                                self.preview_focus_idx =
                                    (self.preview_focus_idx + 1) % sim_cards.len();
                            }
                        });
                    }
                    if let Some((focus_title, _, focus_off)) =
                        sim_cards.get(self.preview_focus_idx)
                    {
                        let tag = if *focus_off { " [Officiel]" } else { "" };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("{}{}", focus_title, tag))
                                    .small()
                                    .color(pal.muted),
                            )
                            .truncate(),
                        );
                    } else {
                        ui_theme::pill_badge(
                            ui,
                            if is_flam {
                                "Écran FLAM • Aperçu direct"
                            } else {
                                "Aperçu pack STUdio"
                            },
                            pal.input_bg,
                            pal.muted,
                        );
                    }
                    ui.add_space(4.0);
                });
            });

            cols[1].add_space(10.0);

            // Carte Contenu structuré (dossiers & compteurs façon maquette 2)
            ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Contenu du pack")
                            .size(14.5)
                            .strong()
                            .color(pal.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("↻ Actualiser").clicked() {
                            self.refresh_tree_preview();
                        }
                    });
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("tree_preview_scroll")
                    .max_height(195.0)
                    .show(ui, |ui| {
                        if self.tree_preview.is_empty() {
                            ui.label(
                                egui::RichText::new(
                                    "Sélectionne un dossier ou télécharge un podcast dans Podcasts RSS.",
                                )
                                .color(pal.muted),
                            );
                        } else if !root_folders.is_empty() {
                            for (name, count) in &root_folders {
                                ui.horizontal(|ui| {
                                    ui.colored_label(pal.accent2, "▸");
                                    let count_lbl = format!("({})", count);
                                    let max_name_w = (ui.available_width() - 56.0).max(80.0);
                                    ui.add_sized(
                                        [max_name_w, 18.0],
                                        egui::Label::new(egui::RichText::new(name).color(pal.text))
                                            .truncate(),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(count_lbl)
                                                    .small()
                                                    .color(pal.muted),
                                            );
                                        },
                                    );
                                });
                            }
                            ui.add_space(6.0);
                            egui::CollapsingHeader::new(
                                egui::RichText::new("Voir le détail des fichiers")
                                    .small()
                                    .color(pal.muted),
                            )
                            .default_open(false)
                            .show(ui, |ui| {
                                for line in &self.tree_preview {
                                    let clean = line
                                        .replace("📂 ", "▸ ")
                                        .replace("🎵 ", "♪ ");
                                    ui.monospace(clean);
                                }
                            });
                        } else {
                            for line in &self.tree_preview {
                                let clean =
                                    line.replace("📂 ", "▸ ").replace("🎵 ", "♪ ");
                                ui.monospace(clean);
                            }
                        }
                    });
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    let summary = if !root_folders.is_empty() {
                        format!("{} fichiers • {} catégories", total_mp3, root_folders.len())
                    } else {
                        format!("{} fichiers détectés", total_mp3)
                    };
                    ui_theme::pill_badge(ui, &summary, pal.input_bg, pal.muted);
                });
            });
        });
    }

    fn start_generate_blueprint(&mut self) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.progress = 0.1;
        self.progress_label = "Gemini rédige le scénario interactif...".into();

        let gemini_cfg = self.gemini_cfg.clone();
        let req = StoryGenRequest {
            prompt: self.story_prompt.clone(),
            age_group: self.story_age_group.clone(),
            num_quests: self.story_num_quests,
            target_scenes: self.story_target_scenes,
        };
        let tx = self.tx.clone();

        thread::spawn(move || {
            let client = Client::builder()
                .timeout(Duration::from_secs(120))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
                .build()
                .unwrap_or_default();

            let _ = tx.send(WorkerEvent::Log(format!(
                "🧠 Génération du scénario avec {} ({} quêtes, ~{} scènes)...",
                gemini_cfg.text_model, req.num_quests, req.target_scenes
            )));
            match gemini::generate_interactive_story(&client, &gemini_cfg, &req) {
                Ok(mut bp) => {
                    let report = validate_and_repair_blueprint(&mut bp);
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "✅ Scénario \"{}\" prêt : {} scènes atteignables, {} états compilés, {} fins, {} quêtes débloquables.",
                        bp.title,
                        report.reachable_scenes,
                        report.compiled_states,
                        report.endings_count,
                        report.unlockable_quests.len()
                    )));
                    for w in &report.warnings {
                        let _ = tx.send(WorkerEvent::Log(format!("⚠️ {}", w)));
                    }
                    let _ = tx.send(WorkerEvent::InteractiveStoryReady(bp, report));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur génération scénario : {}", e)));
                }
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn start_build_interactive_pack(&mut self, auto_sync: bool) {
        let Some(bp) = self.current_blueprint.clone() else {
            return;
        };
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.progress = 0.05;
        self.progress_label = "Production audio multi-voix & images FLAM...".into();

        let cfg = InteractiveBuildConfig {
            target_format: self.story_target_format,
            gemini_cfg: self.gemini_cfg.clone(),
            image_mode: self.story_image_mode,
            ai_choice_images: self.story_ai_choice_images,
            boost_db: self.boost_db,
            output_zip: self.story_output_zip.clone(),
            auto_sync_after_build: auto_sync,
        };
        let engine_dir = self.engine_dir.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            if let Err(e) = build_interactive_pack_from_blueprint(&bp, &cfg, &engine_dir, &tx) {
                let _ = tx.send(WorkerEvent::Log(format!(
                    "❌ Erreur construction pack interactif : {}",
                    e
                )));
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn start_autonomous_interactive_pipeline(&mut self, auto_sync: bool) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.progress = 0.05;
        self.progress_label = "Mode autonome : création du scénario...".into();

        let req = StoryGenRequest {
            prompt: self.story_prompt.clone(),
            age_group: self.story_age_group.clone(),
            num_quests: self.story_num_quests,
            target_scenes: self.story_target_scenes,
        };
        let cfg = InteractiveBuildConfig {
            target_format: self.story_target_format,
            gemini_cfg: self.gemini_cfg.clone(),
            image_mode: self.story_image_mode,
            ai_choice_images: self.story_ai_choice_images,
            boost_db: self.boost_db,
            output_zip: self.story_output_zip.clone(),
            auto_sync_after_build: auto_sync,
        };
        let engine_dir = self.engine_dir.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let client = Client::builder()
                .timeout(Duration::from_secs(120))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
                .build()
                .unwrap_or_default();

            let _ = tx.send(WorkerEvent::Log(format!(
                "🚀 Mode autonome ({}) démarré...",
                cfg.target_format.label()
            )));
            match gemini::generate_interactive_story(&client, &cfg.gemini_cfg, &req) {
                Ok(mut bp) => {
                    let report = validate_and_repair_blueprint(&mut bp);
                    let _ = tx.send(WorkerEvent::InteractiveStoryReady(bp.clone(), report));
                    if let Err(e) = build_interactive_pack_from_blueprint(&bp, &cfg, &engine_dir, &tx) {
                        let _ = tx.send(WorkerEvent::Log(format!(
                            "❌ Erreur construction pack interactif : {}",
                            e
                        )));
                    }
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur génération scénario : {}", e)));
                }
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn preview_current_scene_audio(&mut self) {
        let Some(bp) = self.current_blueprint.clone() else {
            return;
        };
        let Some(scene) = self.simulator.current_scene(&bp).cloned() else {
            return;
        };
        let engine_dir = self.engine_dir.clone();
        let boost_db = self.boost_db;
        let tx = self.tx.clone();

        thread::spawn(move || {
            ensure_edge_tts_installed(&engine_dir, &tx);
            let has_ffmpeg = check_ffmpeg_available();
            let cache_dir = std::env::temp_dir().join("lunii_scene_preview");
            let client = Client::new();
            match synthesize_scene_audio_mp3(
                &scene,
                &bp.characters,
                &cache_dir,
                &engine_dir,
                &client,
                boost_db,
                has_ffmpeg,
                &tx,
            ) {
                Ok(bytes) => {
                    let out = cache_dir.join("current_scene_preview.mp3");
                    if fs::write(&out, &bytes).is_ok() {
                        let _ = tx.send(WorkerEvent::Log(format!(
                            "🎵 Lecture de la scène \"{}\"",
                            scene.title
                        )));
                        #[cfg(windows)]
                        {
                            let mut cmd = Command::new("cmd");
                            configure_background_cmd(&mut cmd);
                            let _ = cmd
                                .args(["/C", "start", "", &out.to_string_lossy()])
                                .spawn();
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!(
                        "❌ Erreur aperçu audio scène : {}",
                        e
                    )));
                }
            }
        });
    }

    fn render_interactive_tab(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        ui.horizontal(|ui| {
            ui.heading("✨ Histoire Interactive IA");
            ui.separator();
            if self.gemini_cfg.api_key.trim().is_empty() {
                ui_theme::pill_badge(ui, "Clé Gemini manquante", pal.warning.linear_multiply(0.22), pal.warning);
                if ui.button("⚙️ Configurer").clicked() {
                    self.active_tab = ActiveTab::Settings;
                }
            } else {
                ui_theme::pill_badge(ui, "✔ Gemini prêt", pal.success.linear_multiply(0.2), pal.success);
            }
        });
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.strong("🔑 Configuration API Gemini");
                ui.horizontal(|ui| {
                    ui.label("Clé :");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.gemini_cfg.api_key)
                            .password(!self.show_api_key)
                            .hint_text("AIza... (ou variable GEMINI_API_KEY)")
                            .desired_width(240.0),
                    );
                    if ui.button(if self.show_api_key { "🙈" } else { "👁" }).clicked() {
                        self.show_api_key = !self.show_api_key;
                    }
                    if ui.button("💾 Sauvegarder").clicked() {
                        match self.gemini_cfg.save(&self.app_root) {
                            Ok(()) => self.logs.push("💾 Configuration Gemini sauvegardée dans gemini_config.json.".into()),
                            Err(e) => self.logs.push(format!("❌ Erreur sauvegarde config Gemini : {}", e)),
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Modèle scénario :");
                    egui::ComboBox::from_id_salt("gemini_text_model")
                        .selected_text(&self.gemini_cfg.text_model)
                        .show_ui(ui, |ui| {
                            for &m in TEXT_MODELS {
                                ui.selectable_value(&mut self.gemini_cfg.text_model, m.to_string(), m);
                            }
                        });
                });

                ui.horizontal(|ui| {
                    ui.label("Modèle images :");
                    egui::ComboBox::from_id_salt("gemini_image_model")
                        .selected_text(&self.gemini_cfg.image_model)
                        .show_ui(ui, |ui| {
                            for &m in IMAGE_MODELS {
                                ui.selectable_value(&mut self.gemini_cfg.image_model, m.to_string(), m);
                            }
                        });
                });
            });

            cols[0].add_space(4.0);
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.strong("Moteur cible :");
                ui.horizontal(|ui| {
                    let prev = self.story_target_format;
                    ui.selectable_value(
                        &mut self.story_target_format,
                        TargetFormat::FlamNative,
                        TargetFormat::FlamNative.label(),
                    );
                    ui.selectable_value(
                        &mut self.story_target_format,
                        TargetFormat::LuniiStudio,
                        TargetFormat::LuniiStudio.label(),
                    );
                    if self.story_target_format != prev {
                        self.story_output_zip =
                            replace_pack_extension(&self.story_output_zip, self.story_target_format);
                        if self.story_target_format == TargetFormat::LuniiStudio && self.story_num_quests > 4 {
                            self.story_num_quests = 4;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.strong("📝 Décris ton histoire interactive :");
                ui.add(
                    egui::TextEdit::multiline(&mut self.story_prompt)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );

                ui.horizontal(|ui| {
                    ui.label("Âge :");
                    egui::ComboBox::from_id_salt("story_age_group")
                        .selected_text(&self.story_age_group)
                        .show_ui(ui, |ui| {
                            for age in ["5-7 ans", "7-10 ans", "9-12 ans"] {
                                ui.selectable_value(&mut self.story_age_group, age.to_string(), age);
                            }
                        });

                    let max_q = if self.story_target_format == TargetFormat::FlamNative {
                        8
                    } else {
                        4
                    };
                    ui.label("Quêtes :");
                    ui.add(egui::Slider::new(&mut self.story_num_quests, 1..=max_q));
                });

                ui.horizontal(|ui| {
                    ui.label("Scènes cibles :");
                    ui.add(egui::Slider::new(&mut self.story_target_scenes, 6..=14));
                });

                ui.horizontal(|ui| {
                    ui.label("Images :");
                    egui::ComboBox::from_id_salt("story_image_mode")
                        .selected_text(self.story_image_mode.label())
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            for mode in [
                                InteractiveImageMode::Gemini,
                                InteractiveImageMode::Pollinations,
                                InteractiveImageMode::TextCard,
                            ] {
                                ui.selectable_value(&mut self.story_image_mode, mode, mode.label());
                            }
                        });
                });

                ui.checkbox(
                    &mut self.story_ai_choice_images,
                    "Illustrations IA pour chaque choix (mode Lunii STUdio)",
                );

                ui.horizontal(|ui| {
                    ui.label("🔊 Boost audio :");
                    ui.add(egui::Slider::new(&mut self.boost_db, 0.0..=10.0).suffix(" dB"));
                });

                ui.horizontal(|ui| {
                    ui.label(format!(
                        "📦 Sortie (.{}) :",
                        self.story_target_format.extension()
                    ));
                    let mut s = self.story_output_zip.to_string_lossy().to_string();
                    if ui.text_edit_singleline(&mut s).changed() {
                        self.story_output_zip = PathBuf::from(s);
                    }
                    if ui.button("Choisir...").clicked() {
                        let dialog = match self.story_target_format {
                            TargetFormat::FlamNative => rfd::FileDialog::new()
                                .add_filter("Pack natif FLAM", &["pk"]),
                            TargetFormat::LuniiStudio => rfd::FileDialog::new()
                                .add_filter("Archive Lunii STUdio", &["zip"]),
                        };
                        if let Some(f) = dialog.save_file() {
                            self.story_output_zip = f;
                        }
                    }
                });
            });

            cols[0].add_space(6.0);
            cols[0].horizontal(|ui| {
                if ui
                    .add_enabled(!self.is_busy, egui::Button::new("🧠 1. Générer le scénario"))
                    .clicked()
                {
                    self.start_generate_blueprint();
                }

                let has_bp = self.current_blueprint.is_some();
                let btn_lbl = format!(
                    "📦 2. Générer (.{})",
                    self.story_target_format.extension()
                );
                if ui
                    .add_enabled(!self.is_busy && has_bp, egui::Button::new(btn_lbl))
                    .clicked()
                {
                    self.start_build_interactive_pack(false);
                }
            });

            cols[0].add_space(4.0);
            if cols[0]
                .add_enabled(
                    !self.is_busy,
                    ui_theme::primary_button("🚀 Mode Autonome Complet (Scénario + Pack + Sync FLAM)", pal)
                        .min_size(egui::vec2(360.0, 36.0)),
                )
                .clicked()
            {
                self.start_autonomous_interactive_pipeline(true);
            }

            cols[0].add_space(4.0);
            cols[0].horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.current_blueprint.is_some(),
                        egui::Button::new("💾 Sauvegarder JSON"),
                    )
                    .clicked()
                {
                    if let Some(ref bp) = self.current_blueprint {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Scénario JSON", &["json"])
                            .set_file_name(format!("{}.json", slugify_filename(&bp.title)))
                            .save_file()
                        {
                            if let Ok(txt) = serde_json::to_string_pretty(bp) {
                                let _ = fs::write(&path, txt);
                                self.logs.push(format!("💾 Scénario sauvegardé : {:?}", path));
                            }
                        }
                    }
                }

                if ui.button("📂 Charger JSON").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Scénario JSON", &["json"])
                        .pick_file()
                    {
                        match fs::read_to_string(&path)
                            .map_err(anyhow::Error::from)
                            .and_then(|txt| Ok(serde_json::from_str::<StoryBlueprint>(&txt)?))
                        {
                            Ok(mut bp) => {
                                let report = validate_and_repair_blueprint(&mut bp);
                                self.simulator.start(&bp);
                                self.logs.push(format!(
                                    "📂 Scénario \"{}\" chargé ({} scènes).",
                                    bp.title, report.reachable_scenes
                                ));
                                self.current_blueprint = Some(bp);
                                self.current_report = Some(report);
                            }
                            Err(e) => {
                                self.logs.push(format!("❌ Impossible de charger le JSON : {}", e));
                            }
                        }
                    }
                }
            });

            // Colonne droite : Simulateur interactif FLAM
            cols[1].heading("🎮 Simulateur & Vérification du Scénario");
            cols[1].add_space(4.0);

            if let Some(bp) = self.current_blueprint.clone() {
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong(&bp.title);
                    ui.label(&bp.synopsis);
                    if let Some(ref rep) = self.current_report {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(
                                egui::Color32::LIGHT_GREEN,
                                format!("✔ {} scènes", rep.reachable_scenes),
                            );
                            ui.label(format!("| {} états compilés", rep.compiled_states));
                            ui.label(format!("| {} fins", rep.endings_count));
                            ui.label(format!("| {} quêtes", rep.unlockable_quests.len()));
                            if !rep.warnings.is_empty() {
                                ui.colored_label(
                                    egui::Color32::YELLOW,
                                    format!("| ⚠ {} alertes", rep.warnings.len()),
                                );
                            }
                        });
                    }
                });

                cols[1].add_space(6.0);
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong("Personnages & Voix gratuites (edge-tts) :");
                    ui.horizontal_wrapped(|ui| {
                        for c in &bp.characters {
                            ui.label(format!("• {} ({})", c.name, c.voice_profile));
                        }
                    });
                });

                cols[1].add_space(6.0);
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong("Quêtes / Objets débloqués :");
                    if bp.quests.is_empty() {
                        ui.label("Aucune quête définie.");
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for q in &bp.quests {
                                let unlocked = self.simulator.is_quest_unlocked(&bp, &q.id);
                                if unlocked {
                                    ui.colored_label(
                                        egui::Color32::LIGHT_GREEN,
                                        format!("✅ {}", q.name),
                                    );
                                } else {
                                    ui.colored_label(
                                        egui::Color32::GRAY,
                                        format!("🔒 {}", q.name),
                                    );
                                }
                            }
                        });
                    }
                });

                cols[1].add_space(6.0);
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if let Some(scene) = self.simulator.current_scene(&bp) {
                            ui.strong(format!("📍 {}", scene.title));
                        }
                        if ui.button("🔊 Écouter cette scène").clicked() {
                            self.preview_current_scene_audio();
                        }
                        if ui.button("🔄 Recommencer").clicked() {
                            self.simulator.start(&bp);
                        }
                    });

                    if let Some(ref banner) = self.simulator.last_banner {
                        ui.colored_label(egui::Color32::from_rgb(255, 220, 100), banner);
                    }

                    ui.separator();
                    let mut chosen: Option<usize> = None;
                    egui::ScrollArea::vertical()
                        .max_height(210.0)
                        .show(ui, |ui| {
                            if let Some(scene) = self.simulator.current_scene(&bp) {
                                for line in &scene.dialogues {
                                    let speaker = bp
                                        .characters
                                        .iter()
                                        .find(|c| c.id == line.speaker_id)
                                        .map(|c| c.name.as_str())
                                        .unwrap_or(&line.speaker_id);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.strong(format!("[{}] :", speaker));
                                        ui.label(&line.text);
                                    });
                                }

                                ui.add_space(8.0);
                                if scene.is_ending {
                                    ui.colored_label(
                                        egui::Color32::LIGHT_GREEN,
                                        "🎉 FIN DE L'AVENTURE ! Cliquez sur 'Recommencer' pour tester un autre chemin.",
                                    );
                                } else {
                                    let choices = self.simulator.visible_choices(&bp);
                                    for (idx, ch, unlocked) in choices {
                                        let label = if unlocked {
                                            if ch.requires_quest.is_some() {
                                                format!("✨ {} (débloqué !)", ch.label)
                                            } else {
                                                format!("➡ {}", ch.label)
                                            }
                                        } else {
                                            format!("🔒 {} (verrouillé)", ch.label)
                                        };
                                        if ui.button(label).clicked() {
                                            chosen = Some(idx);
                                        }
                                    }
                                }
                            }
                        });

                    if let Some(idx) = chosen {
                        self.simulator.select_choice(&bp, idx);
                    }
                });
            } else {
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label("Comment créer une histoire interactive FLAM en 3 étapes :");
                    ui.label("1. Renseigne ta clé API Gemini et clique sur Sauvegarder (ou dans Paramètres).");
                    ui.label("2. Décris ton univers, tes héros et le nombre de quêtes à débloquer.");
                    ui.label("3. Clique sur '1. Générer le scénario' pour tester ici, ou lance le 'Mode Autonome Complet'.");
                });
            }
        });
    }

    fn spawn_fetch_rss(&mut self, url: String) {
        if self.is_busy || url.trim().is_empty() {
            return;
        }
        self.rss_url_input = url.clone();
        self.is_busy = true;
        self.progress = 0.2;
        self.progress_label = "Chargement du flux RSS...".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            match podcast_rss::fetch_rss_feed(&url) {
                Ok(feed) => {
                    let _ = tx.send(WorkerEvent::RssFeedLoaded(feed));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur RSS : {}", e)));
                }
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn spawn_search_rss(&mut self) {
        let q = self.rss_search_query.trim().to_string();
        if self.is_busy || q.is_empty() {
            return;
        }
        self.is_busy = true;
        self.progress = 0.2;
        self.progress_label = "Recherche Apple Podcasts FR...".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            match podcast_rss::search_itunes_podcasts(&q) {
                Ok(res) => {
                    let _ = tx.send(WorkerEvent::RssSearchResults(res));
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur recherche : {}", e)));
                }
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn spawn_download_rss(&mut self, open_in_creator: bool) {
        let Some(feed) = self.rss_current_feed.clone() else {
            return;
        };
        if self.is_busy {
            return;
        }
        let dir_name = podcast_rss::sanitize_filename_part(&feed.title);
        let out_dir = self.rss_download_base_dir.join(&dir_name);
        let title = feed.title.clone();
        let group_by_theme = self.rss_group_by_theme;
        let themes = podcast_rss::parse_theme_list(&self.theme_list_input);
        let gemini_cfg = self.gemini_cfg.clone();
        self.is_busy = true;
        self.progress = 0.05;
        self.progress_label = format!("Téléchargement de \"{}\"...", title);
        let tx = self.tx.clone();

        thread::spawn(move || {
            let tx_prog = tx.clone();
            let theme_opt = if group_by_theme {
                let g_ref = if gemini_cfg.api_key.trim().is_empty() {
                    None
                } else {
                    Some(&gemini_cfg)
                };
                Some((themes.as_slice(), g_ref))
            } else {
                None
            };
            match podcast_rss::download_selected_episodes_with_options(
                &feed,
                &out_dir,
                theme_opt,
                move |p, msg| {
                    let _ = tx_prog.send(WorkerEvent::Progress(p, msg.clone()));
                    if msg.starts_with("⚠️") || msg.starts_with("✨") || msg.starts_with("🧠") {
                        let _ = tx_prog.send(WorkerEvent::Log(msg));
                    }
                },
            ) {
                Ok((dir, count)) => {
                    let _ = tx.send(WorkerEvent::RssDownloadCompleted {
                        dir,
                        title,
                        count,
                        open_in_creator,
                    });
                }
                Err(e) => {
                    let _ = tx.send(WorkerEvent::Log(format!("❌ Erreur téléchargement : {}", e)));
                }
            }
            let _ = tx.send(WorkerEvent::Progress(1.0, "Prêt".into()));
            let _ = tx.send(WorkerEvent::Finished);
        });
    }

    fn render_podcast_rss_tab(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Podcasts RSS Enfants").size(22.0).strong().color(pal.text));
            ui.separator();
            ui_theme::pill_badge(
                ui,
                &format!("{} flux vérifiés", podcast_rss::PRESET_KIDS_PODCASTS.len()),
                pal.accent2.linear_multiply(0.2),
                pal.accent2,
            );
        });
        ui.add_space(8.0);
        ui.columns(2, |cols| {
            cols[0].label(egui::RichText::new("Catalogue jeunesse (1 clic)").strong().color(pal.text));
            cols[0].add_space(4.0);

            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new("Sélection prédéfinie").small().color(pal.muted));
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("rss_presets_scroll")
                    .auto_shrink([false, true])
                    .max_height(240.0)
                    .show(ui, |ui| {
                        let mut load_url: Option<String> = None;
                        for p in podcast_rss::PRESET_KIDS_PODCASTS {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(!self.is_busy, egui::Button::new("↓ Charger"))
                                    .clicked()
                                {
                                    load_url = Some(p.feed_url.to_string());
                                }
                                let meta = format!(" — {} ({})", p.author, p.age);
                                let full_hover = format!("{}{}", p.title, meta);
                                let mut job = egui::text::LayoutJob::default();
                                job.append(
                                    p.title,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: egui::FontId::proportional(13.5),
                                        color: pal.text,
                                        ..Default::default()
                                    },
                                );
                                job.append(
                                    &meta,
                                    0.0,
                                    egui::TextFormat {
                                        font_id: egui::FontId::proportional(11.5),
                                        color: pal.muted,
                                        ..Default::default()
                                    },
                                );
                                ui.add(egui::Label::new(job).truncate())
                                    .on_hover_text(full_hover);
                            });
                        }
                        if let Some(u) = load_url {
                            self.spawn_fetch_rss(u);
                        }
                    });
            });

            cols[0].add_space(8.0);
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new("Rechercher un podcast français (Apple Podcasts)").strong().color(pal.text));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let search_w = (ui.available_width() - 92.0).max(100.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.rss_search_query)
                            .hint_text("Ex: histoires enfants, dinosaures, fables...")
                            .desired_width(search_w),
                    );
                    if ui
                        .add_enabled(!self.is_busy, egui::Button::new("Chercher"))
                        .clicked()
                    {
                        self.spawn_search_rss();
                    }
                });
                if !self.rss_search_results.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("rss_search_scroll")
                        .auto_shrink([false, true])
                        .max_height(120.0)
                        .show(ui, |ui| {
                            let mut pick: Option<String> = None;
                            for r in &self.rss_search_results {
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(!self.is_busy, egui::Button::new("↓"))
                                        .on_hover_text("Charger ce flux")
                                        .clicked()
                                    {
                                        pick = Some(r.feed_url.clone());
                                    }
                                    let full_label = format!(
                                        "{} — {} ({} ép.)",
                                        r.title, r.author, r.track_count
                                    );
                                    ui.add(egui::Label::new(&full_label).truncate())
                                        .on_hover_text(&full_label);
                                });
                            }
                            if let Some(u) = pick {
                                self.spawn_fetch_rss(u);
                            }
                        });
                }
            });

            cols[0].add_space(8.0);
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(egui::RichText::new("Ou coller directement une URL RSS").strong().color(pal.text));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let url_w = (ui.available_width() - 122.0).max(100.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.rss_url_input)
                            .hint_text("https://.../feed.xml")
                            .desired_width(url_w),
                    );
                    if ui
                        .add_enabled(!self.is_busy, egui::Button::new("↓ Charger flux"))
                        .clicked()
                    {
                        let u = self.rss_url_input.clone();
                        self.spawn_fetch_rss(u);
                    }
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Dossier de destination des MP3 téléchargés").small().color(pal.muted));
                ui.horizontal(|ui| {
                    let mut s = self.rss_download_base_dir.to_string_lossy().to_string();
                    let dir_w = (ui.available_width() - 98.0).max(100.0);
                    if ui
                        .add(egui::TextEdit::singleline(&mut s).desired_width(dir_w))
                        .changed()
                    {
                        self.rss_download_base_dir = PathBuf::from(s);
                    }
                    if ui.button("Parcourir...").clicked() {
                        if let Some(f) = rfd::FileDialog::new().pick_folder() {
                            self.rss_download_base_dir = f;
                        }
                    }
                });
            });

            // Colonne droite : Liste des épisodes du flux RSS chargé
            cols[1].label(egui::RichText::new("Épisodes disponibles").strong().color(pal.text));
            cols[1].add_space(4.0);

            if let Some(ref mut feed) = self.rss_current_feed {
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong(format!(
                        "{} ({} épisodes)",
                        feed.title,
                        feed.episodes.len()
                    ));
                    if !feed.author.is_empty() {
                        ui.weak(&feed.author);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Filtre :");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.rss_episode_filter)
                                .hint_text("Filtrer par titre...")
                                .desired_width(150.0),
                        );
                        if ui.button("Tout").clicked() {
                            for e in &mut feed.episodes {
                                e.selected = true;
                            }
                        }
                        if ui.button("10 derniers").clicked() {
                            for (i, e) in feed.episodes.iter_mut().enumerate() {
                                e.selected = i < 10;
                            }
                        }
                        if ui.button("20 derniers").clicked() {
                            for (i, e) in feed.episodes.iter_mut().enumerate() {
                                e.selected = i < 20;
                            }
                        }
                        if ui.button("Aucun").clicked() {
                            for e in &mut feed.episodes {
                                e.selected = false;
                            }
                        }
                    });
                });

                let filter_lc = self.rss_episode_filter.trim().to_lowercase();
                let mut selected_count = 0usize;
                cols[1].add_space(6.0);
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("rss_episodes_scroll")
                        .auto_shrink([false, true])
                        .max_height(310.0)
                        .show(ui, |ui| {
                            for ep in &mut feed.episodes {
                                if ep.selected {
                                    selected_count += 1;
                                }
                                if !filter_lc.is_empty()
                                    && !ep.title.to_lowercase().contains(&filter_lc)
                                {
                                    continue;
                                }
                                let mut parts = Vec::new();
                                if !ep.duration.is_empty() {
                                    parts.push(ep.duration.clone());
                                }
                                if !ep.pub_date.is_empty() {
                                    parts.push(ep.pub_date.clone());
                                }
                                let meta = if parts.is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({})", parts.join(" · "))
                                };
                                ui.checkbox(&mut ep.selected, format!("{}{}", ep.title, meta));
                            }
                        });
                });

                cols[1].add_space(6.0);
                cols[1].checkbox(
                    &mut self.rss_group_by_theme,
                    "Classer automatiquement par thèmes (Contes, Mythologie, Princesses...)",
                );
                if self.rss_group_by_theme {
                    cols[1].horizontal(|ui| {
                        ui.label("Thèmes :");
                        let theme_w = (ui.available_width() - 105.0).max(120.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.theme_list_input)
                                .desired_width(theme_w),
                        );
                        if ui.button("↺").on_hover_text("Thèmes par défaut").clicked() {
                            self.theme_list_input = podcast_rss::DEFAULT_THEMES_STR.to_string();
                        }
                    });
                }

                cols[1].add_space(6.0);
                cols[1].horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            !self.is_busy && selected_count > 0,
                            egui::Button::new(format!("↓ Télécharger ({})", selected_count)),
                        )
                        .clicked()
                    {
                        self.spawn_download_rss(false);
                    }
                    if ui
                        .add_enabled(
                            !self.is_busy && selected_count > 0,
                            ui_theme::primary_button(
                                format!(
                                    "↓ Télécharger ({}) & Ouvrir dans Atelier Packs",
                                    selected_count
                                ),
                                pal,
                            ),
                        )
                        .clicked()
                    {
                        self.spawn_download_rss(true);
                    }
                });
            } else {
                ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new("Comment récupérer un podcast pour FLAM ou Lunii :").strong().color(pal.text));
                    ui.add_space(4.0);
                    ui.label("1. Clique sur '↓ Charger' à côté d'un podcast du catalogue.");
                    ui.label("   (ou fais une recherche Apple Podcasts FR / colle une URL RSS.)");
                    ui.label("2. Coche les épisodes voulus (les 10 derniers sont pré-cochés).");
                    ui.label("3. Clique sur 'Télécharger & Ouvrir dans Atelier Packs' pour créer ton pack !");
                });
            }

            if let Some((ref dir, ref title)) = self.rss_last_downloaded_dir {
                cols[1].add_space(4.0);
                cols[1].label(format!("Dernier téléchargement : {} -> {:?}", title, dir));
            }
        });
    }

    fn render_sync_tab(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        let portable_exe = find_portable_lunii_qt_exe(&self.engine_dir);
        let source_installed = self.engine_dir.join("lunii-qt.py").exists();
        let engine_ready = portable_exe.is_some() || source_installed;

        ui.horizontal(|ui| {
            ui.heading("🎧 Ma FLAM / Lunii USB");
            ui.separator();
            if engine_ready {
                ui_theme::pill_badge(ui, "✔ Lunii.QT intégré", pal.success.linear_multiply(0.2), pal.success);
            } else {
                ui_theme::pill_badge(ui, "⚠ Lunii.QT absent", pal.warning.linear_multiply(0.2), pal.warning);
            }

            if ui
                .add_enabled(
                    !self.is_busy,
                    egui::Button::new(if engine_ready {
                        "🔄 Réparer / Mettre à jour Lunii.QT (GitHub)"
                    } else {
                        "⬇️ Installer Lunii.QT automatiquement (GitHub)"
                    }),
                )
                .clicked()
            {
                self.is_busy = true;
                install_or_update_lunii_qt(self.engine_dir.clone(), self.tx.clone());
            }

            if engine_ready {
                if ui.button("🖥️ Ouvrir la fenêtre complète Lunii.QT").clicked() {
                    if let Some(exe) = portable_exe {
                        let mut cmd = Command::new(&exe);
                        if let Some(parent) = exe.parent() {
                            cmd.current_dir(parent);
                        }
                        let _ = cmd.spawn();
                    } else {
                        let py = get_venv_python(&self.engine_dir);
                        let mut cmd = Command::new(py);
                        configure_background_cmd(&mut cmd);
                        let _ = cmd.current_dir(&self.engine_dir).arg("lunii-qt.py").spawn();
                    }
                }
            }
        });

        ui.separator();

        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    source_installed && !self.is_busy,
                    egui::Button::new("🔍 Détecter ma Lunii / FLAM"),
                )
                .clicked()
            {
                self.is_busy = true;
                let eng = self.engine_dir.clone();
                let tx = self.tx.clone();
                thread::spawn(move || {
                    run_lunii_qt_bridge_cmd(&eng, &["status"], &tx);
                    let _ = tx.send(WorkerEvent::Finished);
                });
            }

            if ui
                .add_enabled(
                    source_installed && !self.is_busy,
                    egui::Button::new("📥 Importer un Pack (Officiel .pk / .7z ou STUdio .zip)"),
                )
                .clicked()
            {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Packs Lunii & Officiels", &["zip", "7z", "pk"])
                    .pick_files()
                {
                    self.is_busy = true;
                    let eng = self.engine_dir.clone();
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        for (i, file) in files.iter().enumerate() {
                            let _ = tx.send(WorkerEvent::Progress(
                                i as f32 / files.len().max(1) as f32,
                                format!("Import USB de {:?}...", file.file_name().unwrap_or_default()),
                            ));
                            run_lunii_qt_bridge_cmd(&eng, &["import", &file.to_string_lossy()], &tx);
                        }
                        let _ = tx.send(WorkerEvent::Progress(1.0, "Import terminé".into()));
                        let _ = tx.send(WorkerEvent::Finished);
                    });
                }
            }

            if let Some(ref last_zip) = self.last_created_zip.clone() {
                if ui
                    .add_enabled(
                        source_installed && !self.is_busy,
                        egui::Button::new(format!(
                            "🚀 Envoyer {:?}",
                            last_zip.file_name().unwrap_or_default()
                        )),
                    )
                    .clicked()
                {
                    self.is_busy = true;
                    let eng = self.engine_dir.clone();
                    let zip_str = last_zip.to_string_lossy().to_string();
                    let tx = self.tx.clone();
                    thread::spawn(move || {
                        let _ = tx.send(WorkerEvent::Progress(0.3, "Chiffrement et transfert USB en cours...".into()));
                        run_lunii_qt_bridge_cmd(&eng, &["import", &zip_str], &tx);
                        let _ = tx.send(WorkerEvent::Progress(1.0, "Transfert terminé".into()));
                        let _ = tx.send(WorkerEvent::Finished);
                    });
                }
            }

            if ui
                .add_enabled(
                    source_installed && !self.is_busy,
                    egui::Button::new("🌐 Actualiser la base Officielle Luniistore"),
                )
                .clicked()
            {
                self.is_busy = true;
                let eng = self.engine_dir.clone();
                let tx = self.tx.clone();
                thread::spawn(move || {
                    run_lunii_qt_bridge_cmd(&eng, &["refresh_db"], &tx);
                    let _ = tx.send(WorkerEvent::Finished);
                });
            }
        });

        ui.add_space(8.0);

        ui_theme::card_frame(pal).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if self.device_status.connected {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::LIGHT_GREEN,
                        format!("🟢 {} connectée sur {}", self.device_status.model, self.device_status.mount),
                    );
                    ui.separator();
                    ui.label(format!("Firmware : {}", self.device_status.fw));
                    ui.separator();
                    ui.label(format!("SNU : {}", self.device_status.snu));
                    if self.device_status.total_mb > 0 {
                        ui.separator();
                        ui.label(format!(
                            "💾 {:.2} Go libres / {:.2} Go",
                            self.device_status.free_mb as f64 / 1024.0,
                            self.device_status.total_mb as f64 / 1024.0
                        ));
                    }
                    ui.separator();
                    ui.strong(format!("{} histoires installées", self.device_status.stories.len()));
                });
            } else {
                ui.label("🔌 Branche ta Lunii ou ta FLAM en USB (allumée), puis clique sur 'Détecter ma Lunii / FLAM'.");
            }
        });

        ui.add_space(8.0);

        ui.strong("📚 Histoires actuellement présentes sur la conteuse :");
        ui.add_space(4.0);

        let stories_snapshot = self.device_status.stories.clone();
        let ctx_sync = ui.ctx().clone();
        let story_thumbs: Vec<Option<egui::TextureId>> = stories_snapshot
            .iter()
            .map(|st| self.get_or_load_flam_story_tex(&ctx_sync, &st.uuid))
            .collect();
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                egui::Grid::new("stories_grid")
                    .striped(true)
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        ui.strong("");
                        ui.strong("Origine");
                        ui.strong("Titre de l'histoire");
                        ui.strong("UUID");
                        ui.strong("Actions");
                        ui.end_row();

                        for (idx_st, st) in stories_snapshot.into_iter().enumerate() {
                            if let Some(tid) = story_thumbs.get(idx_st).copied().flatten() {
                                ui.add(
                                    egui::Image::new(egui::load::SizedTexture::new(
                                        tid,
                                        egui::vec2(28.0, 36.0),
                                    ))
                                    .rounding(egui::Rounding::same(4.0)),
                                );
                            } else {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(28.0, 36.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    rect,
                                    egui::Rounding::same(4.0),
                                    pal.input_bg,
                                );
                            }
                            if st.origin == "Officiel" {
                                ui_theme::pill_badge(ui, "Officiel", pal.accent2.linear_multiply(0.2), pal.accent2);
                            } else {
                                ui_theme::pill_badge(ui, "Custom", pal.accent.linear_multiply(0.2), pal.accent);
                            }

                            let uuid_lc = st.uuid.to_lowercase();
                            let is_editable = st.origin != "Officiel" || st.name.starts_with("Unknown");
                            if is_editable {
                                let saved_title = self
                                    .custom_story_titles
                                    .get(&uuid_lc)
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        if st.name.starts_with("Unknown") {
                                            String::new()
                                        } else {
                                            st.name.clone()
                                        }
                                    });
                                let draft = self
                                    .story_title_drafts
                                    .entry(uuid_lc.clone())
                                    .or_insert_with(|| saved_title.clone());
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(draft)
                                            .hint_text("Nom de l'histoire...")
                                            .desired_width(240.0),
                                    );
                                    let trimmed = draft.trim().to_string();
                                    let dirty = !trimmed.is_empty() && trimmed != saved_title;
                                    let save_clicked = ui
                                        .add_enabled(dirty, egui::Button::new("💾"))
                                        .on_hover_text("Enregistrer ce nom")
                                        .clicked();
                                    let enter_pressed =
                                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && dirty;
                                    if save_clicked || enter_pressed {
                                        self.custom_story_titles.insert(uuid_lc.clone(), trimmed.clone());
                                        let _ = save_custom_story_titles(
                                            &self.app_root,
                                            &self.custom_story_titles,
                                        );
                                        if let Some(ds) = self
                                            .device_status
                                            .stories
                                            .iter_mut()
                                            .find(|x| x.uuid.eq_ignore_ascii_case(&uuid_lc))
                                        {
                                            ds.name = trimmed.clone();
                                        }
                                        self.logs.push(format!(
                                            "🏷️ Nom enregistré pour {} : \"{}\"",
                                            &st.uuid[..8.min(st.uuid.len())],
                                            trimmed
                                        ));
                                        if source_installed {
                                            let eng = self.engine_dir.clone();
                                            let u = st.uuid.clone();
                                            let new_t = trimmed;
                                            let tx = self.tx.clone();
                                            thread::spawn(move || {
                                                run_lunii_qt_bridge_cmd(
                                                    &eng,
                                                    &["rename", &u, &new_t],
                                                    &tx,
                                                );
                                            });
                                        }
                                    }
                                });
                            } else {
                                ui.label(&st.name);
                            }

                            ui.monospace(&st.uuid[..8.min(st.uuid.len())]);

                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(!self.is_busy, egui::Button::new("📤 Exporter"))
                                    .clicked()
                                {
                                    if let Some(out_dir) = rfd::FileDialog::new().pick_folder() {
                                        self.is_busy = true;
                                        let eng = self.engine_dir.clone();
                                        let u = st.uuid.clone();
                                        let out_s = out_dir.to_string_lossy().to_string();
                                        let tx = self.tx.clone();
                                        thread::spawn(move || {
                                            run_lunii_qt_bridge_cmd(&eng, &["export", &u, &out_s], &tx);
                                            let _ = tx.send(WorkerEvent::Finished);
                                        });
                                    }
                                }

                                if ui
                                    .add_enabled(!self.is_busy, egui::Button::new("🗑️ Supprimer"))
                                    .clicked()
                                {
                                    self.is_busy = true;
                                    let eng = self.engine_dir.clone();
                                    let u = st.uuid.clone();
                                    let tx = self.tx.clone();
                                    thread::spawn(move || {
                                        run_lunii_qt_bridge_cmd(&eng, &["remove", &u], &tx);
                                        let _ = tx.send(WorkerEvent::Finished);
                                    });
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        ui.heading("⚙️ Paramètres");
        ui.add_space(8.0);

        ui.columns(2, |cols| {
            ui_theme::card_frame(pal).show(&mut cols[0], |ui| {
                ui.strong("🔑 API Gemini (Histoires IA & Classement Thèmes)");
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Clé gratuite sur https://aistudio.google.com/apikey")
                        .small()
                        .color(pal.muted),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.gemini_cfg.api_key)
                            .password(!self.show_api_key)
                            .hint_text("AIza... ou GEMINI_API_KEY")
                            .desired_width(260.0),
                    );
                    if ui.button(if self.show_api_key { "🙈" } else { "👁" }).clicked() {
                        self.show_api_key = !self.show_api_key;
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Modèle scénario :");
                    egui::ComboBox::from_id_salt("settings_gemini_text")
                        .selected_text(&self.gemini_cfg.text_model)
                        .show_ui(ui, |ui| {
                            for &m in TEXT_MODELS {
                                ui.selectable_value(&mut self.gemini_cfg.text_model, m.to_string(), m);
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label("Modèle images :");
                    egui::ComboBox::from_id_salt("settings_gemini_img")
                        .selected_text(&self.gemini_cfg.image_model)
                        .show_ui(ui, |ui| {
                            for &m in IMAGE_MODELS {
                                ui.selectable_value(&mut self.gemini_cfg.image_model, m.to_string(), m);
                            }
                        });
                });
                ui.add_space(6.0);
                if ui.add(ui_theme::primary_button("💾 Sauvegarder Gemini", pal)).clicked() {
                    match self.gemini_cfg.save(&self.app_root) {
                        Ok(()) => self.logs.push("💾 Configuration Gemini sauvegardée.".into()),
                        Err(e) => self.logs.push(format!("❌ Erreur sauvegarde Gemini : {}", e)),
                    }
                }
            });

            ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                ui.strong("🎨 Apparence & Préférences");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let prev = self.theme;
                    ui.selectable_value(&mut self.theme, AppTheme::Dark, "🌙 Studio Sombre (A)");
                    ui.selectable_value(&mut self.theme, AppTheme::Light, "☀ Atelier Clair (B)");
                    if self.theme != prev {
                        ui_theme::apply_theme(ui.ctx(), self.theme);
                    }
                });
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Dossier de téléchargement des podcasts").small().color(pal.muted));
                ui.horizontal(|ui| {
                    let mut p = self.rss_download_base_dir.to_string_lossy().to_string();
                    if ui.text_edit_singleline(&mut p).changed() {
                        self.rss_download_base_dir = PathBuf::from(p);
                    }
                    if ui.button("Parcourir...").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.rss_download_base_dir = d;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Thèmes de classement par défaut").small().color(pal.muted));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.theme_list_input)
                            .desired_width(280.0),
                    );
                    if ui.button("↺").on_hover_text("Thèmes par défaut").clicked() {
                        self.theme_list_input = podcast_rss::DEFAULT_THEMES_STR.to_string();
                    }
                });
            });

            cols[1].add_space(8.0);
            ui_theme::card_frame(pal).show(&mut cols[1], |ui| {
                ui.horizontal(|ui| {
                    ui.strong("🔧 Dépendances système");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("↻ Vérifier").clicked() {
                            let eng = self.engine_dir.clone();
                            let tx = self.tx.clone();
                            thread::spawn(move || {
                                let status = detect_deps_status(&eng);
                                let _ = tx.send(WorkerEvent::DepsStatusUpdated(status));
                            });
                        }
                    });
                });
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label("FFmpeg (Audio / M4A→MP3) :");
                    if self.deps_status.ffmpeg_ok {
                        ui_theme::pill_badge(
                            ui,
                            "✔ Détecté",
                            pal.success.linear_multiply(0.2),
                            pal.success,
                        );
                    } else {
                        ui_theme::pill_badge(
                            ui,
                            "⚠ Introuvable",
                            pal.warning.linear_multiply(0.2),
                            pal.warning,
                        );
                        if ui
                            .add_enabled(!self.is_busy, egui::Button::new("Installer FFmpeg"))
                            .clicked()
                        {
                            self.is_busy = true;
                            self.show_logs = true;
                            install_ffmpeg_async(
                                self.engine_dir.clone(),
                                get_exe_dir(),
                                self.app_root.clone(),
                                self.tx.clone(),
                            );
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Python 3 (Pont USB & Voix) :");
                    if self.deps_status.python_ok {
                        let lbl = if self.deps_status.python_label.is_empty() {
                            "✔ Détecté".to_string()
                        } else {
                            format!("✔ {}", self.deps_status.python_label)
                        };
                        ui_theme::pill_badge(
                            ui,
                            &lbl,
                            pal.success.linear_multiply(0.2),
                            pal.success,
                        );
                    } else {
                        ui_theme::pill_badge(
                            ui,
                            "⚠ Introuvable",
                            pal.warning.linear_multiply(0.2),
                            pal.warning,
                        );
                        if ui
                            .add_enabled(!self.is_busy, egui::Button::new("Installer Python 3"))
                            .clicked()
                        {
                            self.is_busy = true;
                            self.show_logs = true;
                            install_python_async(self.engine_dir.clone(), self.tx.clone());
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Lunii.QT (Synchro USB) :");
                    if self.deps_status.lunii_qt_ok {
                        ui_theme::pill_badge(
                            ui,
                            "✔ Installé",
                            pal.success.linear_multiply(0.2),
                            pal.success,
                        );
                    } else {
                        ui_theme::pill_badge(
                            ui,
                            "⚠ Non installé",
                            pal.warning.linear_multiply(0.2),
                            pal.warning,
                        );
                        if ui
                            .add_enabled(!self.is_busy, egui::Button::new("Installer Lunii.QT"))
                            .clicked()
                        {
                            self.is_busy = true;
                            self.show_logs = true;
                            install_or_update_lunii_qt(self.engine_dir.clone(), self.tx.clone());
                        }
                    }
                });

                if self.deps_checked && !self.deps_status.all_ready() {
                    ui.add_space(8.0);
                    if ui
                        .add_enabled(
                            !self.is_busy,
                            ui_theme::primary_button("Tout installer automatiquement", pal),
                        )
                        .clicked()
                    {
                        self.is_busy = true;
                        self.show_logs = true;
                        install_missing_deps_async(
                            self.engine_dir.clone(),
                            get_exe_dir(),
                            self.app_root.clone(),
                            self.deps_status.clone(),
                            self.tx.clone(),
                        );
                    }
                }

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "Les voix neuronales gratuites (edge-tts) s'installent automatiquement au premier besoin.",
                    )
                    .small()
                    .color(pal.muted),
                );
            });
        });
    }
}

fn load_app_window_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/app_icon.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 780.0])
        .with_min_inner_size([940.0, 640.0]);
    if let Some(icon) = load_app_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Lunii & FLAM Studio",
        options,
        Box::new(|cc| Ok(Box::new(LuniiStudioApp::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::clean_story_title_and_part;

    #[test]
    fn cleans_en_dash_and_comma_part() {
        assert_eq!(
            clean_story_title_and_part("Heidi, première partie – d’après le roman de Johanna Spiry"),
            (None, "Heidi".to_string(), Some(1))
        );
    }

    #[test]
    fn cleans_en_dash_author_suffix() {
        assert_eq!(
            clean_story_title_and_part("La Belle et la bête – d’après Madame Leprince de Beaumont"),
            (None, "La Belle et la bête".to_string(), None)
        );
    }

    #[test]
    fn extracts_collection_and_part_number() {
        assert_eq!(
            clean_story_title_and_part(
                "COLLECTION LES GRANDS CLASSIQUES - 01 - Chérie FM - Cendrillon (Partie 2)"
            ),
            (
                Some("Les Grands Classiques".to_string()),
                "Cendrillon".to_string(),
                Some(2)
            )
        );
    }

    #[test]
    fn keeps_subtitle_without_author() {
        assert_eq!(
            clean_story_title_and_part("De Gaïa à Athéna - la naissance des dieux"),
            (None, "De Gaïa à Athéna - la naissance des dieux".to_string(), None)
        );
    }

    #[test]
    fn waveform_trimmer_respects_intro_outro_flags() {
        use super::{WaveformTrimmer, WINDOW_SEC};

        let total_sec = 240.0;
        let len = (total_sec / WINDOW_SEC).round() as usize;
        let mut env = vec![0.12f32; len];
        // Silence de 2s à t = 175s (240 - 65)
        let s_start = (174.0 / WINDOW_SEC).round() as usize;
        let s_end = (176.0 / WINDOW_SEC).round() as usize;
        for v in &mut env[s_start..s_end] {
            *v = 0.001;
        }

        let t_off = WaveformTrimmer::new(false, None, 53.0, false, 65.0, 5.0).unwrap();
        assert_eq!(t_off.detect_story_start(&env), 0.0);
        assert_eq!(t_off.detect_story_end(&env, total_sec), None);

        let t_on = WaveformTrimmer::new(false, None, 53.0, true, 65.0, 5.0).unwrap();
        let end = t_on.detect_story_end(&env, total_sec).expect("outro silence non détecté");
        assert!((end - 175.0).abs() < 2.0, "end={end}");
    }

    #[test]
    fn reads_uuid_and_title_from_plain_pk() {
        use super::read_plain_pk_uuid_and_title;
        use std::io::Write;
        use uuid::Uuid;
        use zip::write::SimpleFileOptions;
        use zip::ZipWriter;

        let u = Uuid::new_v4();
        let tmp = std::env::temp_dir().join(format!("title_test_{}.plain.pk", u));
        {
            let file = std::fs::File::create(&tmp).unwrap();
            let mut zw = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zw.start_file("uuid.bin", opts).unwrap();
            zw.write_all(u.as_bytes()).unwrap();
            zw.start_file("info.plain", opts).unwrap();
            zw.write_all("Conte-moi l'aventure !\nConte-moi l'aventure !\n0\nConte-moi l'aventure !\nLunii Pack Builder".as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        let parsed = read_plain_pk_uuid_and_title(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(parsed, (u.to_string().to_lowercase(), "Conte-moi l'aventure !".to_string()));
    }

    #[test]
    fn deps_status_reports_missing_names() {
        use super::DepsStatus;

        let all_ok = DepsStatus {
            ffmpeg_ok: true,
            python_ok: true,
            python_label: "Python 3.12.4".to_string(),
            lunii_qt_ok: true,
        };
        assert!(all_ok.all_ready());
        assert!(all_ok.missing_names().is_empty());

        let partial = DepsStatus {
            ffmpeg_ok: false,
            python_ok: true,
            python_label: "Python 3.12.4".to_string(),
            lunii_qt_ok: false,
        };
        assert!(!partial.all_ready());
        assert_eq!(partial.missing_names(), vec!["FFmpeg", "Lunii.QT"]);

        let none = DepsStatus::default();
        assert!(!none.all_ready());
        assert_eq!(none.missing_names(), vec!["Python 3", "FFmpeg", "Lunii.QT"]);
    }

    #[test]
    fn parses_python3_version_output() {
        use super::parse_python3_version_output;

        assert_eq!(
            parse_python3_version_output("Python 3.12.4\r\n"),
            Some("Python 3.12.4".to_string())
        );
        assert_eq!(parse_python3_version_output(""), None);
        assert_eq!(parse_python3_version_output("Python 2.7.18"), None);
    }

    #[test]
    fn loads_existing_flam_uuid_from_sidecar_and_plain_pk() {
        use super::load_existing_flam_uuid;
        use std::io::Write;
        use uuid::Uuid;
        use zip::write::SimpleFileOptions;
        use zip::ZipWriter;

        let base = std::env::temp_dir().join(format!("flam_uuid_rec_{}", Uuid::new_v4()));
        let input_dir = base.join("src_pack");
        let out_dir = base.join("out");
        std::fs::create_dir_all(&input_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let pk_uuid = Uuid::new_v4();
        let pk_path = out_dir.join("conte-moi.plain.pk");
        {
            let file = std::fs::File::create(&pk_path).unwrap();
            let mut zw = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zw.start_file("uuid.bin", opts).unwrap();
            zw.write_all(pk_uuid.as_bytes()).unwrap();
            zw.start_file("info.plain", opts).unwrap();
            zw.write_all("Conte-moi l'aventure !\nConte-moi l'aventure !\n0\nDesc\nAuthor".as_bytes())
                .unwrap();
            zw.finish().unwrap();
        }

        // Récupération par correspondance de titre sur un .plain.pk existant
        let other_out = out_dir.join("autre-nom.plain.pk");
        let found = load_existing_flam_uuid(
            &input_dir,
            &other_out,
            "Conte moi l’aventure",
            &[out_dir.as_path()],
        );
        assert_eq!(found.map(|(u, _)| u), Some(pk_uuid));

        // Priorité au fichier sidecar .flam_pack_uuid
        let sidecar_uuid = Uuid::new_v4();
        std::fs::write(input_dir.join(".flam_pack_uuid"), sidecar_uuid.to_string()).unwrap();
        let found_sc = load_existing_flam_uuid(
            &input_dir,
            &pk_path,
            "Conte-moi l'aventure !",
            &[out_dir.as_path()],
        );
        assert_eq!(found_sc.map(|(u, _)| u), Some(sidecar_uuid));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn loads_flam_story_cover_from_device_thumbnail_lif() {
        use super::load_flam_story_cover_from_device;
        use image::{DynamicImage, Rgb, RgbImage};
        use uuid::Uuid;

        let base = std::env::temp_dir().join(format!("flam_cov_test_{}", Uuid::new_v4()));
        let uuid = "c103c95c-a852-4d8f-9c03-82f3814b572d";
        let img_dir = base.join("str").join(uuid).join("img");
        std::fs::create_dir_all(&img_dir).unwrap();

        let src = DynamicImage::ImageRgb8(RgbImage::from_pixel(120, 160, Rgb([40, 140, 210])));
        let lif_bytes = crate::lif::encode_flam_thumbnail_lif(&src).unwrap();
        std::fs::write(img_dir.join("thumbnail.lif"), &lif_bytes).unwrap();

        let loaded = load_flam_story_cover_from_device(&base.to_string_lossy(), uuid)
            .expect("thumbnail.lif non chargé");
        assert!(loaded.width() > 0 && loaded.width() <= 104);
        assert!(loaded.height() > 0 && loaded.height() <= 104);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_organizes_parenthesized_book_chapters_on_disk() {
        use super::{auto_organize_and_clean_filenames, WorkerEvent};
        use std::sync::mpsc;
        use uuid::Uuid;

        let base = std::env::temp_dir().join(format!("hp_org_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        for name in [
            "05 - Le Chemin de Traverse (Harry Potter 1, chapitre 5).mp3",
            "06 - Rendez-vous sur la voie 9 3 4 (Harry Potter 1, chapitre 6).mp3",
            "100 - Dudley Détraqué (Harry Potter 5, chapitre 1).mp3",
            "101 - Crises de bec (Harry Potter 5, chapitre 2).mp3",
        ] {
            std::fs::write(base.join(name), b"ID3test").unwrap();
        }

        let (tx, _rx) = mpsc::channel::<WorkerEvent>();
        auto_organize_and_clean_filenames(&base, &tx).unwrap();

        assert!(base
            .join("Harry Potter 1")
            .join("05 - Le Chemin de Traverse.mp3")
            .exists());
        assert!(base
            .join("Harry Potter 1")
            .join("06 - Rendez-vous sur la voie 9 3 4.mp3")
            .exists());
        assert!(base
            .join("Harry Potter 5")
            .join("01 - Dudley Détraqué.mp3")
            .exists());
        assert!(base
            .join("Harry Potter 5")
            .join("02 - Crises de bec.mp3")
            .exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn python_bridge_script_includes_required_imports() {
        use super::PYTHON_BRIDGE_SCRIPT;

        for needle in [
            "import sys",
            "import os",
            "import json",
            "import zipfile",
            "from pathlib import Path",
            "from uuid import UUID",
            "hasattr(_ff, \"input\")",
            "ffmpeg-python",
        ] {
            assert!(
                PYTHON_BRIDGE_SCRIPT.contains(needle),
                "Import manquant dans PYTHON_BRIDGE_SCRIPT : {}",
                needle
            );
        }
    }
}
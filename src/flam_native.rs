//! Moteur natif FLAM couleur (`.plain.pk`) :
//! - Images `.lif` plein écran (`320x212`) + vignette bibliothèque (`<=104x104`)
//! - Audio MP3 stéréo 44,1 kHz + index binaire `.mp3map`
//! - Lecteur Lua 5.4 / LVGL validé sur matériel réel FLAM :
//!   * Point d'entrée `function setup()`
//!   * `audio.load(0, "<piste>.mp3", "<piste>.mp3map")` + `audio.play()`
//!   * `progression.save` / `progression.load` pour la reprise persistante
//!   * `context_menu.set_entries` pour le menu latéral
//!   * Aucun `lv.timer.new` ni `lv.EVENT_KEY` (qui figent le firmware)

use crate::lif::{encode_flam_thumbnail_lif, encode_rgb_image_to_lif};
use crate::story_engine::StoryBlueprint;
use anyhow::Result;
use image::imageops::FilterType;
use image::DynamicImage;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Épisode audio prêt pour le moteur natif FLAM (MP3 stéréo 44,1 kHz).
pub struct FlamMp3Episode {
    pub title: String,
    pub mp3_bytes: Vec<u8>,
}

/// Histoire / dossier regroupant un ou plusieurs épisodes.
pub struct FlamMp3Story {
    pub title: String,
    pub image: DynamicImage,
    pub episodes: Vec<FlamMp3Episode>,
}

/// Données complètes d'un pack MP3 natif FLAM.
pub struct FlamMp3PackData {
    pub uuid: Option<Uuid>,
    pub title: String,
    pub author: String,
    pub cover_image: DynamicImage,
    pub stories: Vec<FlamMp3Story>,
}

/// Ressources visuelles et audio d'une scène d'histoire interactive IA.
pub struct FlamInteractiveSceneAsset {
    pub scene_id: String,
    pub image: DynamicImage,
    pub mp3_bytes: Vec<u8>,
}

/// Données complètes d'une histoire interactive IA native FLAM.
pub struct FlamInteractivePackData {
    pub uuid: Option<Uuid>,
    pub blueprint: StoryBlueprint,
    pub author: String,
    pub cover_image: DynamicImage,
    pub scenes: Vec<FlamInteractiveSceneAsset>,
}

/// Calcule un identifiant court déterministe basé sur le hash SHA-256 d'une clé.
pub fn stable_short_id(prefix: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.trim().to_lowercase().as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    format!("{}_{}", prefix, &digest[..12])
}

fn compute_stable_pack_ids(data: &FlamMp3PackData) -> (Vec<String>, Vec<Vec<String>>) {
    let mut used_story_ids = HashSet::new();
    let mut used_ep_ids = HashSet::new();
    let mut story_ids = Vec::with_capacity(data.stories.len());
    let mut ep_ids = Vec::with_capacity(data.stories.len());

    for story in &data.stories {
        let base_st = stable_short_id("st", &story.title);
        let mut st_id = base_st.clone();
        let mut suffix = 2usize;
        while !used_story_ids.insert(st_id.clone()) {
            st_id = format!("{}_{}", base_st, suffix);
            suffix += 1;
        }
        story_ids.push(st_id);

        let mut cur_eps = Vec::with_capacity(story.episodes.len());
        for ep in &story.episodes {
            let key = format!("{}|{}", story.title, ep.title);
            let base_ep = stable_short_id("ep", &key);
            let mut ep_id = base_ep.clone();
            let mut ep_suffix = 2usize;
            while !used_ep_ids.insert(ep_id.clone()) {
                ep_id = format!("{}_{}", base_ep, ep_suffix);
                ep_suffix += 1;
            }
            cur_eps.push(ep_id);
        }
        ep_ids.push(cur_eps);
    }

    (story_ids, ep_ids)
}

fn configure_bg(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

/// Génère la table d'index binaire `.mp3map` attendue par le firmware FLAM :
/// - `total_samples` (`u32` LE, échantillons PCM entrelacés = trames × échantillons/trame × canaux)
/// - suivi de paires `(byte_offset: u32 LE, sample_offset: u32 LE)` environ chaque seconde.
pub fn generate_mp3map(mp3_bytes: &[u8]) -> Vec<u8> {
    const BITRATES_V1_L3: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const BITRATES_V2_L3: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const SRATES_V1: [u32; 4] = [44100, 48000, 32000, 0];
    const SRATES_V2: [u32; 4] = [22050, 24000, 16000, 0];
    const SRATES_V25: [u32; 4] = [11025, 12000, 8000, 0];

    let mut pos = 0usize;
    if mp3_bytes.len() >= 10 && &mp3_bytes[..3] == b"ID3" {
        let flags = mp3_bytes[5];
        let size = (((mp3_bytes[6] & 0x7F) as usize) << 21)
            | (((mp3_bytes[7] & 0x7F) as usize) << 14)
            | (((mp3_bytes[8] & 0x7F) as usize) << 7)
            | ((mp3_bytes[9] & 0x7F) as usize);
        pos = 10 + size + if (flags & 0x10) != 0 { 10 } else { 0 };
    }

    let mut points: Vec<(u32, u32)> = Vec::new();
    let mut sample_offset: u64 = 0;
    let mut next_sec: u64 = 0;

    while pos + 4 <= mp3_bytes.len() {
        let b0 = mp3_bytes[pos];
        let b1 = mp3_bytes[pos + 1];
        let b2 = mp3_bytes[pos + 2];
        let b3 = mp3_bytes[pos + 3];

        if b0 == 0xFF && (b1 & 0xE0) == 0xE0 {
            let ver = (b1 >> 3) & 0x03;
            let layer = (b1 >> 1) & 0x03;
            let br_idx = ((b2 >> 4) & 0x0F) as usize;
            let sr_idx = ((b2 >> 2) & 0x03) as usize;
            let pad = ((b2 >> 1) & 0x01) as u32;
            let mode = (b3 >> 6) & 0x03;
            let channels: u64 = if mode == 3 { 1 } else { 2 };

            if layer == 1 && ver != 1 {
                let (bitrate_kbps, sample_rate, samples_per_frame, coeff) = if ver == 3 {
                    (BITRATES_V1_L3[br_idx], SRATES_V1[sr_idx], 1152u64, 144u32)
                } else if ver == 2 {
                    (BITRATES_V2_L3[br_idx], SRATES_V2[sr_idx], 576u64, 72u32)
                } else {
                    (BITRATES_V2_L3[br_idx], SRATES_V25[sr_idx], 576u64, 72u32)
                };

                if bitrate_kbps > 0 && sample_rate > 0 {
                    let frame_len =
                        ((coeff * (bitrate_kbps * 1000)) / sample_rate + pad) as usize;
                    if frame_len >= 4 && pos + frame_len <= mp3_bytes.len() {
                        let samples_per_sec = (sample_rate as u64) * channels;
                        if sample_offset >= next_sec * samples_per_sec {
                            points.push((pos as u32, sample_offset as u32));
                            next_sec = (sample_offset / samples_per_sec) + 1;
                        }
                        sample_offset += samples_per_frame * channels;
                        pos += frame_len;
                        continue;
                    }
                }
            }
        }
        pos += 1;
    }

    if points.is_empty() {
        points.push((0, 0));
    }

    let mut out = Vec::with_capacity(4 + points.len() * 8);
    out.extend_from_slice(&(sample_offset as u32).to_le_bytes());
    for (byte_off, samp_off) in points {
        out.extend_from_slice(&byte_off.to_le_bytes());
        out.extend_from_slice(&samp_off.to_le_bytes());
    }
    out
}

/// Redimensionne une image en `320x212` (taille exacte de `window` sur FLAM) et l'encode en `.lif`.
pub fn encode_screen_lif(img: &DynamicImage) -> Result<Vec<u8>> {
    let resized = img.resize_to_fill(320, 212, FilterType::Lanczos3).to_rgb8();
    encode_rgb_image_to_lif(&resized)
}

/// Transcode un flux audio MP3 en MP3 stéréo 44,1 kHz avec ID3v2.4 + Xing (et durée >= 1,3 s
/// pour garantir au moins 2 entrées dans le `.mp3map` attendu par le firmware FLAM).
pub fn transcode_mp3_for_flam_stereo(
    ffmpeg_bin: &Path,
    input_bytes: &[u8],
    cache_dir: &Path,
    cache_key: &str,
) -> Result<Vec<u8>> {
    fs::create_dir_all(cache_dir)?;
    let safe_key: String = cache_key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(40)
        .collect();
    let cached = cache_dir.join(format!("flam_st_{}.mp3", safe_key));
    if cached.is_file() {
        if let Ok(meta) = fs::metadata(&cached) {
            if meta.len() >= 512 {
                return Ok(fs::read(&cached)?);
            }
        }
    }

    let tmp_in = cache_dir.join(format!("flam_in_{}.mp3", safe_key));
    let tmp_out = cache_dir.join(format!("flam_out_{}.mp3", safe_key));
    fs::write(&tmp_in, input_bytes)?;

    let mut cmd_pad = Command::new(ffmpeg_bin);
    configure_bg(&mut cmd_pad);
    let ok_pad = cmd_pad
        .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(&tmp_in)
        .args([
            "-vn",
            "-af",
            "apad=whole_dur=1.3",
            "-ac",
            "2",
            "-ar",
            "44100",
            "-c:a",
            "libmp3lame",
            "-q:a",
            "5",
            "-id3v2_version",
            "4",
            "-write_xing",
            "1",
        ])
        .arg(&tmp_out)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let ok = if ok_pad && tmp_out.is_file() {
        true
    } else {
        let mut cmd_plain = Command::new(ffmpeg_bin);
        configure_bg(&mut cmd_plain);
        cmd_plain
            .args(["-nostdin", "-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&tmp_in)
            .args([
                "-vn",
                "-ac",
                "2",
                "-ar",
                "44100",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "5",
                "-id3v2_version",
                "4",
                "-write_xing",
                "1",
            ])
            .arg(&tmp_out)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    let _ = fs::remove_file(&tmp_in);
    if ok && tmp_out.is_file() {
        let bytes = fs::read(&tmp_out)?;
        if bytes.len() >= 512 {
            let _ = fs::rename(&tmp_out, &cached);
            return Ok(bytes);
        }
    }
    let _ = fs::remove_file(&tmp_out);
    Ok(input_bytes.to_vec())
}

fn lua_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn build_info_plain(title: &str, author: &str) -> String {
    let clean_title = title.replace(['\n', '\r'], " ").trim().to_string();
    let clean_author = if author.trim().is_empty() {
        "Lunii Pack Builder".to_string()
    } else {
        author.replace(['\n', '\r'], " ").trim().to_string()
    };
    format!(
        "{t}\n{t}\n0\n{t}\n{a}",
        t = clean_title,
        a = clean_author
    )
}

fn generate_mp3_player_lua(
    data: &FlamMp3PackData,
    story_ids: &[String],
    ep_ids: &[Vec<String>],
) -> String {
    let mut pack_lua = String::new();
    pack_lua.push_str("local PACK = {\n");
    pack_lua.push_str(&format!("  title = {},\n", lua_str(&data.title)));
    pack_lua.push_str("  cover = \"cover.lif\",\n");
    pack_lua.push_str("  stories = {\n");

    for (si, story) in data.stories.iter().enumerate() {
        let st_id = &story_ids[si];
        pack_lua.push_str("    {\n");
        pack_lua.push_str(&format!("      title = {},\n", lua_str(&story.title)));
        pack_lua.push_str(&format!("      img = \"{}.lif\",\n", st_id));
        pack_lua.push_str("      episodes = {\n");
        for (ei, ep) in story.episodes.iter().enumerate() {
            let ep_id = &ep_ids[si][ei];
            pack_lua.push_str(&format!(
                "        {{ id = {}, title = {}, mp3 = \"{}.mp3\", map = \"{}.mp3map\" }},\n",
                lua_str(ep_id),
                lua_str(&ep.title),
                ep_id,
                ep_id
            ));
        }
        pack_lua.push_str("      },\n");
        pack_lua.push_str("    },\n");
    }

    pack_lua.push_str("  },\n");
    pack_lua.push_str("}\n");

    format!(
        r#"-- Lecteur MP3 natif FLAM couleur (LVGL + Lua 5.4) — Lunii Pack Builder
{pack_lua}
local keep_imgs = {{}}
local current_story = 1
local current_ep = 1
local saved_pos = 0
local done_eps = {{}}
local status_label = nil
local is_paused = false
local show_home
local show_episodes
local play_episode

local function ep_key(si, ei)
    local st = PACK.stories[si]
    local ep = st and st.episodes[ei]
    if ep and ep.id then return ep.id end
    return tostring(si) .. "_" .. tostring(ei)
end

local function clear_screen()
    if document then
        pcall(lv.group.set_editing, document, false)
        pcall(lv.group.remove_all_objs, document)
        pcall(lv.group.set_wrap, document, true)
    end
    pcall(lv.obj.clean, window)
    pcall(lv.obj.clear_flag, window, lv.OBJ_FLAG_SCROLLABLE)
    pcall(lv.obj.set_style_bg_color, window, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
    pcall(lv.obj.set_style_bg_opa, window, lv.OPA_COVER, lv.STATE_DEFAULT)
    keep_imgs = {{}}
    if collectgarbage then
        pcall(collectgarbage, "collect")
    end
end

local function load_bg(lif_name, dim_opa)
    local ok_s, src = pcall(lv.img_src.load, lif_name)
    if ok_s and src then
        table.insert(keep_imgs, src)
        local img = lv.img.new(window)
        lv.obj.set_pos(img, 0, 0)
        lv.img.set_src(img, src)
    end
    if dim_opa and dim_opa > 0 then
        local ov = lv.obj.new(window)
        lv.obj.set_pos(ov, 0, 0)
        lv.obj.set_size(ov, 320, 212)
        lv.obj.clear_flag(ov, lv.OBJ_FLAG_SCROLLABLE)
        lv.obj.set_style_border_width(ov, 0, lv.STATE_DEFAULT)
        lv.obj.set_style_radius(ov, 0, lv.STATE_DEFAULT)
        lv.obj.set_style_bg_color(ov, lv.color.hex(0x020617), lv.STATE_DEFAULT)
        lv.obj.set_style_bg_opa(ov, dim_opa, lv.STATE_DEFAULT)
    end
end

local function save_progress()
    if not progression or not progression.save then return end
    local pos = 0
    if audio and audio.tell then
        local ok_t, t = pcall(audio.tell)
        if ok_t and type(t) == "number" and t > 0 then
            pos = math.floor(t)
        end
    end
    if audio and audio.duration then
        local ok_d, dur = pcall(audio.duration)
        if ok_d and type(dur) == "number" and dur > 10 and pos >= dur * 0.75 then
            done_eps[ep_key(current_story, current_ep)] = true
        end
    end
    done_eps._v2 = true
    pcall(progression.save, "progress", {{
        story = current_story,
        ep = current_ep,
        ep_id = ep_key(current_story, current_ep),
        pos = pos,
        done = done_eps,
    }})
end

local function load_progress()
    if not progression or not progression.load then return nil end
    local ok_p, tbl = pcall(progression.load, "progress")
    if ok_p and type(tbl) == "table" then
        if type(tbl.done) == "table" then
            if tbl.done._v2 == true then
                done_eps = tbl.done
            else
                local migrated = {{ _v2 = true }}
                for k, v in pairs(tbl.done) do
                    if v == true and type(k) == "string" then
                        local si_s, ei_s = k:match("^(%d+)_(%d+)$")
                        if si_s and ei_s then
                            local si_m = tonumber(si_s)
                            local ei_m = tonumber(ei_s)
                            local st_m = si_m and PACK.stories[si_m]
                            local ep_m = st_m and st_m.episodes[ei_m]
                            if ep_m and ep_m.id then
                                migrated[ep_m.id] = true
                            end
                        else
                            migrated[k] = true
                        end
                    end
                end
                done_eps = migrated
            end
        end
        local pos = tonumber(tbl.pos) or 0
        if type(tbl.ep_id) == "string" then
            for si, st in ipairs(PACK.stories) do
                for ei, ep in ipairs(st.episodes) do
                    if ep.id == tbl.ep_id then
                        return {{ story = si, ep = ei, pos = pos }}
                    end
                end
            end
        end
        if type(tbl.story) == "number" then
            local si = math.floor(tbl.story)
            local ei = math.floor(tonumber(tbl.ep) or 1)
            if PACK.stories[si] and PACK.stories[si].episodes[ei] then
                return {{ story = si, ep = ei, pos = pos }}
            end
        end
    end
    return nil
end

local function stop_audio()
    if audio and audio.stop then
        pcall(audio.stop)
    end
    is_paused = false
end

local function quit_app()
    save_progress()
    stop_audio()
    if goto_library then
        pcall(goto_library)
    end
end

local function set_status(txt)
    if status_label then
        pcall(lv.label.set_text, status_label, txt)
    end
end

local function make_btn(parent, text, x, y, w, h, cb, bg_hex)
    local btn = lv.btn.new(parent)
    if x and y then lv.obj.set_pos(btn, x, y) end
    if w and h then lv.obj.set_size(btn, w, h) end
    lv.obj.set_style_bg_color(btn, lv.color.hex(bg_hex or 0x1E293B), lv.STATE_DEFAULT)
    lv.obj.set_style_bg_opa(btn, lv.OPA_COVER, lv.STATE_DEFAULT)
    lv.obj.set_style_border_color(btn, lv.color.hex(0x64748B), lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(btn, 2, lv.STATE_DEFAULT)
    lv.obj.set_style_radius(btn, 8, lv.STATE_DEFAULT)

    lv.obj.set_style_bg_color(btn, lv.color.hex(0xF59E0B), lv.STATE_FOCUSED)
    lv.obj.set_style_border_color(btn, lv.color.hex(0xFFFFFF), lv.STATE_FOCUSED)
    lv.obj.set_style_border_width(btn, 3, lv.STATE_FOCUSED)

    local lbl = lv.label.new(btn)
    lv.label.set_text(lbl, text)
    if lv.label.set_long_mode then
        pcall(lv.label.set_long_mode, lbl, lv.LABEL_LONG_DOT)
    end
    if w then
        pcall(lv.obj.set_width, lbl, math.max(16, w - 12))
    end
    if lv.font and lv.font.nunito_bold_14 then
        lv.obj.set_style_text_font(lbl, lv.font.nunito_bold_14, lv.STATE_DEFAULT)
    end
    lv.obj.set_style_text_color(lbl, lv.color.hex(0xFFFFFF), lv.STATE_DEFAULT)
    lv.obj.center(lbl)

    lv.obj.add_event_cb(btn, function()
        pcall(cb)
    end, lv.EVENT_CLICKED)

    if document then
        lv.group.add_obj(document, btn)
    end
    return btn
end

local function make_list_container(y, h)
    local cont = lv.obj.new(window)
    lv.obj.set_pos(cont, 8, y)
    lv.obj.set_size(cont, 304, h)
    lv.obj.set_style_bg_opa(cont, lv.OPA_TRANSP, lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(cont, 0, lv.STATE_DEFAULT)
    lv.obj.set_style_pad_all(cont, 2, lv.STATE_DEFAULT)
    lv.obj.set_style_pad_row(cont, 6, lv.STATE_DEFAULT)
    lv.obj.set_flex_flow(cont, lv.FLEX_FLOW_COLUMN)
    return cont
end

local function make_header(title_txt)
    local pill = lv.obj.new(window)
    lv.obj.set_pos(pill, 8, 6)
    lv.obj.set_size(pill, 304, 30)
    lv.obj.clear_flag(pill, lv.OBJ_FLAG_SCROLLABLE)
    lv.obj.set_style_bg_color(pill, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
    lv.obj.set_style_bg_opa(pill, lv.OPA_80, lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(pill, 1, lv.STATE_DEFAULT)
    lv.obj.set_style_border_color(pill, lv.color.hex(0x38BDF8), lv.STATE_DEFAULT)
    lv.obj.set_style_radius(pill, 8, lv.STATE_DEFAULT)

    local lbl = lv.label.new(pill)
    lv.label.set_text(lbl, title_txt)
    if lv.label.set_long_mode then
        pcall(lv.label.set_long_mode, lbl, lv.LABEL_LONG_DOT)
    end
    pcall(lv.obj.set_width, lbl, 288)
    if lv.font and lv.font.nunito_bold_14 then
        lv.obj.set_style_text_font(lbl, lv.font.nunito_bold_14, lv.STATE_DEFAULT)
    end
    lv.obj.set_style_text_color(lbl, lv.color.hex(0xFFFFFF), lv.STATE_DEFAULT)
    lv.obj.center(lbl)
    return lbl
end

local function toggle_pause()
    if not audio then return end
    if audio.pause_resume then
        pcall(audio.pause_resume)
    end
    is_paused = not is_paused
    save_progress()
    if is_paused then
        set_status("Pause")
    else
        local st = PACK.stories[current_story]
        local ep = st and st.episodes[current_ep]
        set_status((ep and ep.title) or "Lecture")
    end
end

local function seek_rel(delta)
    if not audio or not audio.seek then return end
    local cur = 0
    if audio.tell then
        local ok_t, t = pcall(audio.tell)
        if ok_t and type(t) == "number" then cur = t end
    end
    local target = math.max(0, cur + delta)
    pcall(audio.seek, target)
    save_progress()
end

local function next_episode()
    done_eps[ep_key(current_story, current_ep)] = true
    local st = PACK.stories[current_story]
    if not st then return end
    if current_ep < #st.episodes then
        play_episode(current_story, current_ep + 1, 0)
    elseif current_story < #PACK.stories then
        play_episode(current_story + 1, 1, 0)
    else
        save_progress()
        show_home()
    end
end

local function prev_episode()
    if current_ep > 1 then
        play_episode(current_story, current_ep - 1, 0)
    elseif current_story > 1 then
        local prev_st = PACK.stories[current_story - 1]
        play_episode(current_story - 1, math.max(1, #prev_st.episodes), 0)
    else
        play_episode(1, 1, 0)
    end
end

local function set_menu(entries)
    if context_menu and context_menu.set_entries then
        pcall(context_menu.set_entries, entries)
    end
end

play_episode = function(si, ei, resume_pos)
    local st = PACK.stories[si]
    if not st or not st.episodes[ei] then
        show_home()
        return
    end
    current_story = si
    current_ep = ei
    saved_pos = tonumber(resume_pos) or 0
    is_paused = false
    local ep = st.episodes[ei]

    clear_screen()
    load_bg(st.img, 0)
    if #st.episodes > 1 then
        make_header(st.title .. " (" .. tostring(ei) .. "/" .. tostring(#st.episodes) .. ")")
        local sub = lv.obj.new(window)
        lv.obj.set_pos(sub, 8, 40)
        lv.obj.set_size(sub, 304, 26)
        lv.obj.clear_flag(sub, lv.OBJ_FLAG_SCROLLABLE)
        lv.obj.set_style_bg_color(sub, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
        lv.obj.set_style_bg_opa(sub, lv.OPA_80, lv.STATE_DEFAULT)
        lv.obj.set_style_border_width(sub, 0, lv.STATE_DEFAULT)
        lv.obj.set_style_radius(sub, 6, lv.STATE_DEFAULT)

        status_label = lv.label.new(sub)
        lv.label.set_text(status_label, ep.title)
        if lv.label.set_long_mode then
            pcall(lv.label.set_long_mode, status_label, lv.LABEL_LONG_DOT)
        end
        pcall(lv.obj.set_width, status_label, 288)
        if lv.font and lv.font.nunito_bold_14 then
            lv.obj.set_style_text_font(status_label, lv.font.nunito_bold_14, lv.STATE_DEFAULT)
        end
        lv.obj.set_style_text_color(status_label, lv.color.hex(0xE2E8F0), lv.STATE_DEFAULT)
        lv.obj.center(status_label)
    else
        status_label = make_header(ep.title)
    end

    -- Barre de controle en bas (y=164..204)
    local bar = lv.obj.new(window)
    lv.obj.set_pos(bar, 6, 162)
    lv.obj.set_size(bar, 308, 44)
    lv.obj.clear_flag(bar, lv.OBJ_FLAG_SCROLLABLE)
    lv.obj.set_style_bg_color(bar, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
    lv.obj.set_style_bg_opa(bar, lv.OPA_80, lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(bar, 1, lv.STATE_DEFAULT)
    lv.obj.set_style_border_color(bar, lv.color.hex(0x475569), lv.STATE_DEFAULT)
    lv.obj.set_style_radius(bar, 10, lv.STATE_DEFAULT)

    make_btn(bar, "<<", 4, 4, 52, 34, prev_episode, 0x1E293B)
    local btn_pp = make_btn(bar, "Pause/Play", 62, 4, 114, 34, toggle_pause, 0x0284C7)
    make_btn(bar, ">>", 182, 4, 52, 34, next_episode, 0x1E293B)
    make_btn(bar, "Menu", 240, 4, 62, 34, function()
        save_progress()
        stop_audio()
        if #st.episodes > 1 then
            show_episodes(si)
        else
            show_home()
        end
    end, 0x334155)

    if document then
        pcall(lv.group.focus_obj, btn_pp)
    end

    set_menu({{
        {{ title = "Pause / Lecture", cb = toggle_pause }},
        {{ title = "-15 secondes", cb = function() seek_rel(-15) end }},
        {{ title = "+15 secondes", cb = function() seek_rel(15) end }},
        {{ title = "Episode suivant", cb = next_episode }},
        {{ title = "Episode precedent", cb = prev_episode }},
        {{ title = "Histoires", cb = function() save_progress(); stop_audio(); show_home() end }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})

    -- Lecture audio FLAM validee sur materiel reel : audio.load(0, mp3, map)
    stop_audio()
    if audio and audio.load then
        local ok_l, ret_l = pcall(audio.load, 0, ep.mp3, ep.map)
        if ok_l and ret_l == 0 then
            if saved_pos > 1 and audio.seek then
                pcall(audio.seek, saved_pos)
            end
            pcall(audio.play)
            save_progress()
        else
            set_status("Err audio " .. tostring(ret_l))
        end
    end
end

show_episodes = function(si)
    local st = PACK.stories[si]
    if not st then
        show_home()
        return
    end
    if #st.episodes == 1 then
        play_episode(si, 1, 0)
        return
    end

    clear_screen()
    load_bg(st.img, lv.OPA_60)
    status_label = make_header(st.title)

    local list = make_list_container(40, 166)
    local first_btn = nil
    local focus_btn = nil
    for ei, ep in ipairs(st.episodes) do
        local is_done = done_eps[ep_key(si, ei)] == true
        local lbl = is_done and ("[Lu] " .. ep.title) or ep.title
        local bg = is_done and 0x14532D or 0x1E293B
        local btn = make_btn(list, lbl, nil, nil, 294, 38, function()
            play_episode(si, ei, 0)
        end, bg)
        if not first_btn then first_btn = btn end
        if not is_done and not focus_btn then focus_btn = btn end
    end
    make_btn(list, "< Retour aux histoires", nil, nil, 294, 38, show_home, 0x334155)

    local target_focus = focus_btn or first_btn
    if document and target_focus then
        pcall(lv.group.focus_obj, target_focus)
    end

    set_menu({{
        {{ title = "Histoires", cb = show_home }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})
end

show_home = function()
    stop_audio()
    clear_screen()
    load_bg(PACK.cover, lv.OPA_50)
    status_label = make_header(PACK.title)

    local list = make_list_container(40, 166)
    local first_btn = nil
    local saved = load_progress()
    if saved then
        local st = PACK.stories[saved.story]
        local ep = st and st.episodes[saved.ep]
        local lbl = ""
        if st and #st.episodes > 1 then
            lbl = "Reprendre : " .. st.title .. " (" .. tostring(saved.ep) .. "/" .. tostring(#st.episodes) .. ")"
        else
            lbl = "Reprendre : " .. ((ep and ep.title) or "suite")
        end
        first_btn = make_btn(list, lbl, nil, nil, 294, 38, function()
            play_episode(saved.story, saved.ep, saved.pos)
        end, 0x0284C7)
    end

    for si, st in ipairs(PACK.stories) do
        local label = st.title
        if #st.episodes > 1 then
            local done_cnt = 0
            for ei = 1, #st.episodes do
                if done_eps[ep_key(si, ei)] == true then
                    done_cnt = done_cnt + 1
                end
            end
            if done_cnt > 0 then
                label = st.title .. " (" .. tostring(done_cnt) .. "/" .. tostring(#st.episodes) .. ")"
            else
                label = st.title .. " (" .. tostring(#st.episodes) .. " ep.)"
            end
        end
        local btn = make_btn(list, label, nil, nil, 294, 38, function()
            show_episodes(si)
        end, 0x1E293B)
        if not first_btn then first_btn = btn end
    end
    make_btn(list, "Bibliotheque", nil, nil, 294, 38, quit_app, 0x475569)

    if document and first_btn then
        pcall(lv.group.focus_obj, first_btn)
    end

    set_menu({{
        {{ title = "Bibliotheque", cb = quit_app }},
    }})
end

function setup()
    pcall(show_home)
end
"#
    )
}

fn generate_interactive_lua(
    data: &FlamInteractivePackData,
    scene_index: &HashMap<String, usize>,
) -> String {
    let bp = &data.blueprint;
    let mut story_lua = String::new();
    story_lua.push_str("local STORY = {\n");
    story_lua.push_str(&format!("  title = {},\n", lua_str(&bp.title)));
    story_lua.push_str(&format!("  start = {},\n", lua_str(&bp.start_scene_id)));
    story_lua.push_str("  cover = \"cover.lif\",\n");

    // Quêtes
    story_lua.push_str("  quests = {\n");
    for q in &bp.quests {
        story_lua.push_str(&format!(
            "    {{ id = {}, name = {}, desc = {} }},\n",
            lua_str(&q.id),
            lua_str(&q.name),
            lua_str(&q.description)
        ));
    }
    story_lua.push_str("  },\n");

    // Scènes
    story_lua.push_str("  scenes = {\n");
    for sc in &bp.scenes {
        let idx = scene_index.get(&sc.id).copied().unwrap_or(0);
        story_lua.push_str(&format!("    [{}] = {{\n", lua_str(&sc.id)));
        story_lua.push_str(&format!("      id = {},\n", lua_str(&sc.id)));
        story_lua.push_str(&format!("      title = {},\n", lua_str(&sc.title)));
        story_lua.push_str(&format!("      img = \"sc_{}.lif\",\n", idx));
        story_lua.push_str(&format!("      mp3 = \"sc_{}.mp3\",\n", idx));
        story_lua.push_str(&format!("      map = \"sc_{}.mp3map\",\n", idx));
        story_lua.push_str(&format!(
            "      is_ending = {},\n",
            if sc.is_ending { "true" } else { "false" }
        ));
        if let Some(ref qid) = sc.unlocks_quest {
            story_lua.push_str(&format!("      unlocks_quest = {},\n", lua_str(qid)));
        }
        story_lua.push_str("      choices = {\n");
        for ch in &sc.choices {
            story_lua.push_str("        {\n");
            story_lua.push_str(&format!("          label = {},\n", lua_str(&ch.label)));
            story_lua.push_str(&format!("          next = {},\n", lua_str(&ch.target_scene_id)));
            if let Some(ref req) = ch.requires_quest {
                story_lua.push_str(&format!("          requires = {},\n", lua_str(req)));
            }
            if let Some(ref forb) = ch.forbids_quest {
                story_lua.push_str(&format!("          forbids = {},\n", lua_str(forb)));
            }
            if let Some(ref hint) = ch.locked_hint_text {
                story_lua.push_str(&format!("          hint = {},\n", lua_str(hint)));
            }
            story_lua.push_str("        },\n");
        }
        story_lua.push_str("      },\n");
        story_lua.push_str("    },\n");
    }
    story_lua.push_str("  },\n");
    story_lua.push_str("}\n");

    format!(
        r#"-- Moteur d'Histoire Interactive IA natif FLAM couleur (Lua 5.4 + LVGL)
{story_lua}
local keep_imgs = {{}}
local status_label = nil
local state = {{ current = STORY.start, quests = {{}}, visited = {{}} }}
local show_home
local show_scene
local show_quests
local show_chapters

local function clear_screen()
    if document then
        pcall(lv.group.set_editing, document, false)
        pcall(lv.group.remove_all_objs, document)
        pcall(lv.group.set_wrap, document, true)
    end
    pcall(lv.obj.clean, window)
    pcall(lv.obj.clear_flag, window, lv.OBJ_FLAG_SCROLLABLE)
    pcall(lv.obj.set_style_bg_color, window, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
    pcall(lv.obj.set_style_bg_opa, window, lv.OPA_COVER, lv.STATE_DEFAULT)
    keep_imgs = {{}}
    if collectgarbage then
        pcall(collectgarbage, "collect")
    end
end

local function load_bg(lif_name, dim_opa)
    local ok_s, src = pcall(lv.img_src.load, lif_name)
    if ok_s and src then
        table.insert(keep_imgs, src)
        local img = lv.img.new(window)
        lv.obj.set_pos(img, 0, 0)
        lv.img.set_src(img, src)
    end
    if dim_opa and dim_opa > 0 then
        local ov = lv.obj.new(window)
        lv.obj.set_pos(ov, 0, 0)
        lv.obj.set_size(ov, 320, 212)
        lv.obj.clear_flag(ov, lv.OBJ_FLAG_SCROLLABLE)
        lv.obj.set_style_border_width(ov, 0, lv.STATE_DEFAULT)
        lv.obj.set_style_radius(ov, 0, lv.STATE_DEFAULT)
        lv.obj.set_style_bg_color(ov, lv.color.hex(0x020617), lv.STATE_DEFAULT)
        lv.obj.set_style_bg_opa(ov, dim_opa, lv.STATE_DEFAULT)
    end
end

local function stop_audio()
    if audio and audio.stop then
        pcall(audio.stop)
    end
end

local function play_scene_audio(sc)
    stop_audio()
    if audio and audio.load and sc then
        local ok_l, ret_l = pcall(audio.load, 0, sc.mp3, sc.map)
        if ok_l and ret_l == 0 then
            pcall(audio.play)
        end
    end
end

local function save_state()
    if not progression or not progression.save then return end
    local q_list = {{}}
    for qid, unlocked in pairs(state.quests) do
        if unlocked then table.insert(q_list, qid) end
    end
    pcall(progression.save, "adventure", {{
        current = state.current,
        quests = q_list,
        visited = state.visited,
    }})
end

local function load_state()
    if not progression or not progression.load then return false end
    local ok, tbl = pcall(progression.load, "adventure")
    if ok and type(tbl) == "table" and type(tbl.current) == "string" and STORY.scenes[tbl.current] then
        local q_map = {{}}
        if type(tbl.quests) == "table" then
            for _, qid in ipairs(tbl.quests) do
                q_map[tostring(qid)] = true
            end
        end
        local vis = {{}}
        if type(tbl.visited) == "table" then
            for _, sid in ipairs(tbl.visited) do
                if STORY.scenes[tostring(sid)] then
                    table.insert(vis, tostring(sid))
                end
            end
        end
        state = {{ current = tbl.current, quests = q_map, visited = vis }}
        return true
    end
    return false
end

local function reset_state()
    state = {{ current = STORY.start, quests = {{}}, visited = {{}} }}
    save_state()
end

local function quest_name(qid)
    for _, q in ipairs(STORY.quests) do
        if q.id == qid then return q.name end
    end
    return qid
end

local function mark_visited(sid)
    for _, v in ipairs(state.visited) do
        if v == sid then return end
    end
    table.insert(state.visited, sid)
end

local function set_status(txt)
    if status_label then
        pcall(lv.label.set_text, status_label, txt)
    end
end

local function quit_app()
    save_state()
    stop_audio()
    if goto_library then
        pcall(goto_library)
    end
end

local function set_menu(entries)
    if context_menu and context_menu.set_entries then
        pcall(context_menu.set_entries, entries)
    end
end

local function make_header(txt, border_hex)
    local pill = lv.obj.new(window)
    lv.obj.set_pos(pill, 8, 6)
    lv.obj.set_size(pill, 304, 30)
    lv.obj.clear_flag(pill, lv.OBJ_FLAG_SCROLLABLE)
    lv.obj.set_style_bg_color(pill, lv.color.hex(0x0F172A), lv.STATE_DEFAULT)
    lv.obj.set_style_bg_opa(pill, lv.OPA_80, lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(pill, 1, lv.STATE_DEFAULT)
    lv.obj.set_style_border_color(pill, lv.color.hex(border_hex or 0x38BDF8), lv.STATE_DEFAULT)
    lv.obj.set_style_radius(pill, 8, lv.STATE_DEFAULT)

    local lbl = lv.label.new(pill)
    lv.label.set_text(lbl, txt)
    if lv.label.set_long_mode then
        pcall(lv.label.set_long_mode, lbl, lv.LABEL_LONG_DOT)
    end
    pcall(lv.obj.set_width, lbl, 288)
    if lv.font and lv.font.nunito_bold_14 then
        lv.obj.set_style_text_font(lbl, lv.font.nunito_bold_14, lv.STATE_DEFAULT)
    end
    lv.obj.set_style_text_color(lbl, lv.color.hex(0xFFFFFF), lv.STATE_DEFAULT)
    lv.obj.center(lbl)
    return lbl
end

local function make_btn(parent, text, w, h, cb, bg_hex)
    local btn = lv.btn.new(parent)
    lv.obj.set_size(btn, w, h)
    lv.obj.set_style_bg_color(btn, lv.color.hex(bg_hex or 0x1E293B), lv.STATE_DEFAULT)
    lv.obj.set_style_bg_opa(btn, lv.OPA_90, lv.STATE_DEFAULT)
    lv.obj.set_style_border_color(btn, lv.color.hex(0x64748B), lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(btn, 2, lv.STATE_DEFAULT)
    lv.obj.set_style_radius(btn, 8, lv.STATE_DEFAULT)

    lv.obj.set_style_bg_color(btn, lv.color.hex(0xF59E0B), lv.STATE_FOCUSED)
    lv.obj.set_style_border_color(btn, lv.color.hex(0xFFFFFF), lv.STATE_FOCUSED)
    lv.obj.set_style_border_width(btn, 3, lv.STATE_FOCUSED)

    local lbl = lv.label.new(btn)
    lv.label.set_text(lbl, text)
    if lv.label.set_long_mode then
        pcall(lv.label.set_long_mode, lbl, lv.LABEL_LONG_DOT)
    end
    pcall(lv.obj.set_width, lbl, math.max(16, w - 14))
    if lv.font and lv.font.nunito_bold_14 then
        lv.obj.set_style_text_font(lbl, lv.font.nunito_bold_14, lv.STATE_DEFAULT)
    end
    lv.obj.set_style_text_color(lbl, lv.color.hex(0xFFFFFF), lv.STATE_DEFAULT)
    lv.obj.center(lbl)

    lv.obj.add_event_cb(btn, function()
        pcall(cb)
    end, lv.EVENT_CLICKED)

    if document then
        lv.group.add_obj(document, btn)
    end
    return btn
end

local function make_list(y, h)
    local cont = lv.obj.new(window)
    lv.obj.set_pos(cont, 8, y)
    lv.obj.set_size(cont, 304, h)
    lv.obj.set_style_bg_opa(cont, lv.OPA_TRANSP, lv.STATE_DEFAULT)
    lv.obj.set_style_border_width(cont, 0, lv.STATE_DEFAULT)
    lv.obj.set_style_pad_all(cont, 2, lv.STATE_DEFAULT)
    lv.obj.set_style_pad_row(cont, 5, lv.STATE_DEFAULT)
    lv.obj.set_flex_flow(cont, lv.FLEX_FLOW_COLUMN)
    return cont
end

show_quests = function()
    stop_audio()
    clear_screen()
    load_bg(STORY.cover, lv.OPA_80)
    status_label = make_header("Quetes & Objets", 0xF59E0B)

    local list = make_list(42, 164)
    local first_btn = nil
    if #STORY.quests == 0 then
        local b = make_btn(list, "Aucune quete speciale", 294, 34, function() show_scene(state.current) end, 0x334155)
        first_btn = b
    else
        for _, q in ipairs(STORY.quests) do
            local ok = state.quests[q.id] == true
            local txt = (ok and "[OK] " or "[?] ") .. q.name
            local bg = ok and 0x15803D or 0x334155
            local b = make_btn(list, txt, 294, 34, function()
                set_status(q.desc)
            end, bg)
            if not first_btn then first_btn = b end
        end
    end
    make_btn(list, "< Retour a l'histoire", 294, 34, function() show_scene(state.current) end, 0x0284C7)

    if document and first_btn then
        pcall(lv.group.focus_obj, first_btn)
    end
    set_menu({{
        {{ title = "Retour a l'histoire", cb = function() show_scene(state.current) end }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})
end

show_chapters = function()
    stop_audio()
    clear_screen()
    load_bg(STORY.cover, lv.OPA_80)
    status_label = make_header("Chapitres visites", 0x38BDF8)

    local list = make_list(42, 164)
    local first_btn = nil
    for _, sid in ipairs(state.visited) do
        local sc = STORY.scenes[sid]
        if sc then
            local b = make_btn(list, sc.title, 294, 34, function() show_scene(sid) end, 0x1E293B)
            if not first_btn then first_btn = b end
        end
    end
    make_btn(list, "< Retour a l'histoire", 294, 34, function() show_scene(state.current) end, 0x0284C7)

    if document and first_btn then
        pcall(lv.group.focus_obj, first_btn)
    end
    set_menu({{
        {{ title = "Retour a l'histoire", cb = function() show_scene(state.current) end }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})
end

show_scene = function(sid)
    local sc = STORY.scenes[sid] or STORY.scenes[STORY.start]
    if not sc then
        show_home()
        return
    end
    state.current = sc.id
    mark_visited(sc.id)

    local header_txt = sc.title
    local border_hex = 0x38BDF8
    if sc.unlocks_quest and not state.quests[sc.unlocks_quest] then
        state.quests[sc.unlocks_quest] = true
        header_txt = "Debloque : " .. quest_name(sc.unlocks_quest)
        border_hex = 0xF59E0B
    end
    save_state()

    clear_screen()
    load_bg(sc.img, 0)
    status_label = make_header(header_txt, border_hex)

    -- Zone basse scrollable pour les choix (laisse l'illustration visible en haut)
    local list = make_list(106, 102)
    local first_btn = nil

    if sc.is_ending or #sc.choices == 0 then
        first_btn = make_btn(list, "Rejouer l'aventure", 294, 34, function()
            reset_state()
            show_scene(STORY.start)
        end, 0x0284C7)
        make_btn(list, "Quetes & Objets", 294, 34, show_quests, 0xB45309)
        make_btn(list, "Bibliotheque", 294, 34, quit_app, 0x475569)
    else
        for _, ch in ipairs(sc.choices) do
            if ch.forbids and state.quests[ch.forbids] then
                -- Choix masque une fois la quete obtenue (anti-boucle)
            else
                local locked = (ch.requires ~= nil) and (not state.quests[ch.requires])
                local label = locked and ("[Verrouille] " .. ch.label) or ch.label
                local bg = locked and 0x334155 or 0x1E293B
                local b = make_btn(list, label, 294, 32, function()
                    if locked then
                        set_status(ch.hint or ("Il faut : " .. quest_name(ch.requires)))
                    else
                        show_scene(ch.next)
                    end
                end, bg)
                if not first_btn then first_btn = b end
            end
        end
    end

    if document and first_btn then
        pcall(lv.group.focus_obj, first_btn)
    end

    set_menu({{
        {{ title = "Pause / Lecture", cb = function() if audio and audio.pause_resume then pcall(audio.pause_resume) end end }},
        {{ title = "Reecouter", cb = function() play_scene_audio(sc) end }},
        {{ title = "Quetes & Objets", cb = show_quests }},
        {{ title = "Chapitres", cb = show_chapters }},
        {{ title = "Nouvelle partie", cb = function() reset_state(); show_scene(STORY.start) end }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})

    play_scene_audio(sc)
end

show_home = function()
    stop_audio()
    clear_screen()
    load_bg(STORY.cover, lv.OPA_50)
    status_label = make_header(STORY.title, 0xF59E0B)

    local list = make_list(54, 152)
    local first_btn = nil
    local has_save = load_state()
    if has_save and state.current ~= STORY.start then
        first_btn = make_btn(list, "Continuer l'aventure", 294, 36, function()
            show_scene(state.current)
        end, 0x0284C7)
    end

    local b_new = make_btn(list, "Nouvelle partie", 294, 36, function()
        reset_state()
        show_scene(STORY.start)
    end, 0x15803D)
    if not first_btn then first_btn = b_new end

    if #STORY.quests > 0 then
        make_btn(list, "Quetes & Objets", 294, 36, show_quests, 0xB45309)
    end
    make_btn(list, "Bibliotheque", 294, 36, quit_app, 0x475569)

    if document and first_btn then
        pcall(lv.group.focus_obj, first_btn)
    end

    set_menu({{
        {{ title = "Nouvelle partie", cb = function() reset_state(); show_scene(STORY.start) end }},
        {{ title = "Quetes & Objets", cb = show_quests }},
        {{ title = "Bibliotheque", cb = quit_app }},
    }})
end

function setup()
    pcall(show_home)
end
"#
    )
}

/// Construit un pack MP3 natif FLAM couleur (`.plain.pk`) prêt pour `Lunii.QT` (`import_flam_plain`).
pub fn build_flam_mp3_pack(output_path: &Path, data: &FlamMp3PackData) -> Result<Uuid> {
    let story_uuid = data.uuid.unwrap_or_else(Uuid::new_v4);
    let (story_ids, ep_ids) = compute_stable_pack_ids(data);
    let info_plain = build_info_plain(&data.title, &data.author);
    let thumb_lif = encode_flam_thumbnail_lif(&data.cover_image)?;
    let cover_lif = encode_screen_lif(&data.cover_image)?;
    let lua = generate_mp3_player_lua(data, &story_ids, &ep_ids);

    let file = File::create(output_path)?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    zip.start_file("uuid.bin", options)?;
    zip.write_all(story_uuid.as_bytes())?;

    zip.start_file("version", options)?;
    zip.write_all(b"3")?;

    zip.start_file("info.plain", options)?;
    zip.write_all(info_plain.as_bytes())?;

    zip.start_file("main.lua", options)?;
    zip.write_all(lua.as_bytes())?;

    zip.start_file("img/thumbnail.lif", options)?;
    zip.write_all(&thumb_lif)?;

    zip.start_file("img/cover.lif", options)?;
    zip.write_all(&cover_lif)?;

    for (si, story) in data.stories.iter().enumerate() {
        let st_id = &story_ids[si];
        let s_lif = encode_screen_lif(&story.image)?;
        zip.start_file(format!("img/{}.lif", st_id), options)?;
        zip.write_all(&s_lif)?;

        for (ei, ep) in story.episodes.iter().enumerate() {
            let ep_id = &ep_ids[si][ei];
            let map = generate_mp3map(&ep.mp3_bytes);
            zip.start_file(format!("sounds/{}.mp3", ep_id), options)?;
            zip.write_all(&ep.mp3_bytes)?;
            zip.start_file(format!("sounds/{}.mp3map", ep_id), options)?;
            zip.write_all(&map)?;
        }
    }

    zip.finish()?;
    Ok(story_uuid)
}

/// Construit une histoire interactive IA native FLAM couleur (`.plain.pk`).
pub fn build_flam_interactive_pack(
    output_path: &Path,
    data: &FlamInteractivePackData,
) -> Result<Uuid> {
    let story_uuid = data.uuid.unwrap_or_else(Uuid::new_v4);
    let info_plain = build_info_plain(&data.blueprint.title, &data.author);
    let thumb_lif = encode_flam_thumbnail_lif(&data.cover_image)?;
    let cover_lif = encode_screen_lif(&data.cover_image)?;

    let mut scene_index: HashMap<String, usize> = HashMap::new();
    for (idx, asset) in data.scenes.iter().enumerate() {
        scene_index.insert(asset.scene_id.clone(), idx);
    }

    let lua = generate_interactive_lua(data, &scene_index);

    let file = File::create(output_path)?;
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    zip.start_file("uuid.bin", options)?;
    zip.write_all(story_uuid.as_bytes())?;

    zip.start_file("version", options)?;
    zip.write_all(b"3")?;

    zip.start_file("info.plain", options)?;
    zip.write_all(info_plain.as_bytes())?;

    zip.start_file("main.lua", options)?;
    zip.write_all(lua.as_bytes())?;

    zip.start_file("img/thumbnail.lif", options)?;
    zip.write_all(&thumb_lif)?;

    zip.start_file("img/cover.lif", options)?;
    zip.write_all(&cover_lif)?;

    for (idx, asset) in data.scenes.iter().enumerate() {
        let sc_lif = encode_screen_lif(&asset.image)?;
        let map = generate_mp3map(&asset.mp3_bytes);
        zip.start_file(format!("img/sc_{}.lif", idx), options)?;
        zip.write_all(&sc_lif)?;
        zip.start_file(format!("sounds/sc_{}.mp3", idx), options)?;
        zip.write_all(&asset.mp3_bytes)?;
        zip.start_file(format!("sounds/sc_{}.mp3map", idx), options)?;
        zip.write_all(&map)?;
    }

    zip.finish()?;
    Ok(story_uuid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lif::decode_lif;
    use crate::story_engine::{StoryChoice, StoryQuest, StoryScene};
    use image::{Rgb, RgbImage};
    use std::io::Read;
    use zip::ZipArchive;

    fn sample_img() -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(320, 240, Rgb([30, 80, 160])))
    }

    #[test]
    fn builds_valid_flam_mp3_plain_pk() {
        let tmp = std::env::temp_dir().join(format!("flam_mp3_test_{}.plain.pk", Uuid::new_v4()));
        let fixed_uuid = Uuid::new_v4();
        let pack = FlamMp3PackData {
            uuid: Some(fixed_uuid),
            title: "Conte-moi l'aventure".into(),
            author: "Test".into(),
            cover_image: sample_img(),
            stories: vec![FlamMp3Story {
                title: "Heidi".into(),
                image: sample_img(),
                episodes: vec![
                    FlamMp3Episode {
                        title: "Partie 1".into(),
                        mp3_bytes: b"ID3dummy1".to_vec(),
                    },
                    FlamMp3Episode {
                        title: "Partie 2".into(),
                        mp3_bytes: b"ID3dummy2".to_vec(),
                    },
                ],
            }],
        };

        let uuid = build_flam_mp3_pack(&tmp, &pack).unwrap();
        assert_eq!(uuid, fixed_uuid);
        let file = File::open(&tmp).unwrap();
        let mut ar = ZipArchive::new(file).unwrap();

        let mut u = Vec::new();
        ar.by_name("uuid.bin").unwrap().read_to_end(&mut u).unwrap();
        assert_eq!(u, uuid.as_bytes());

        let mut cover_lif = Vec::new();
        ar.by_name("img/cover.lif")
            .unwrap()
            .read_to_end(&mut cover_lif)
            .unwrap();
        let (w, h, _) = decode_lif(&cover_lif).unwrap();
        assert_eq!((w, h), (320, 212));

        let mut th_lif = Vec::new();
        ar.by_name("img/thumbnail.lif")
            .unwrap()
            .read_to_end(&mut th_lif)
            .unwrap();
        let (tw, th, _) = decode_lif(&th_lif).unwrap();
        assert!(tw <= 104 && th <= 104);

        let mut lua = String::new();
        ar.by_name("main.lua")
            .unwrap()
            .read_to_string(&mut lua)
            .unwrap();
        assert!(lua.contains("pcall(audio.load, 0,"));
        assert!(lua.contains("done_eps"));
        assert!(lua.contains("tbl.done._v2 == true"));
        assert!(lua.contains("ep_id ="));
        assert!(lua.contains("function setup()"));
        assert!(!lua.contains("lv.timer.new"));
        assert!(!lua.contains("lv.EVENT_KEY"));

        let ep1_id = stable_short_id("ep", "Heidi|Partie 1");
        let ep2_id = stable_short_id("ep", "Heidi|Partie 2");
        let st_id = stable_short_id("st", "Heidi");
        assert!(ar.by_name(&format!("img/{}.lif", st_id)).is_ok());
        assert!(ar.by_name(&format!("sounds/{}.mp3map", ep1_id)).is_ok());
        assert!(ar.by_name(&format!("sounds/{}.mp3map", ep2_id)).is_ok());
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn stable_episode_ids_survive_insertion() {
        let base = FlamMp3PackData {
            uuid: None,
            title: "Conte-moi l'aventure".into(),
            author: "Test".into(),
            cover_image: sample_img(),
            stories: vec![FlamMp3Story {
                title: "Contes".into(),
                image: sample_img(),
                episodes: vec![FlamMp3Episode {
                    title: "Cendrillon".into(),
                    mp3_bytes: b"ID3a".to_vec(),
                }],
            }],
        };
        let with_inserted = FlamMp3PackData {
            uuid: None,
            title: "Conte-moi l'aventure".into(),
            author: "Test".into(),
            cover_image: sample_img(),
            stories: vec![
                FlamMp3Story {
                    title: "Aventures".into(),
                    image: sample_img(),
                    episodes: vec![FlamMp3Episode {
                        title: "Aladdin".into(),
                        mp3_bytes: b"ID3new".to_vec(),
                    }],
                },
                FlamMp3Story {
                    title: "Contes".into(),
                    image: sample_img(),
                    episodes: vec![
                        FlamMp3Episode {
                            title: "Bambi".into(),
                            mp3_bytes: b"ID3b".to_vec(),
                        },
                        FlamMp3Episode {
                            title: "Cendrillon".into(),
                            mp3_bytes: b"ID3a".to_vec(),
                        },
                    ],
                },
            ],
        };

        let (st1, ep1) = compute_stable_pack_ids(&base);
        let (st2, ep2) = compute_stable_pack_ids(&with_inserted);
        assert_eq!(st1[0], st2[1]);
        assert_eq!(ep1[0][0], ep2[1][1]);
    }

    #[test]
    fn builds_valid_flam_interactive_plain_pk() {
        let tmp =
            std::env::temp_dir().join(format!("flam_inter_test_{}.plain.pk", Uuid::new_v4()));
        let bp = StoryBlueprint {
            title: "L'Île des Dragons".into(),
            synopsis: "Une aventure test".into(),
            visual_style: "watercolor children book".into(),
            cover_prompt: "dragon island".into(),
            characters: Vec::new(),
            quests: vec![StoryQuest {
                id: "q_key".into(),
                name: "Clé d'or".into(),
                description: "Ouvre la porte".into(),
            }],
            start_scene_id: "start".into(),
            scenes: vec![
                StoryScene {
                    id: "start".into(),
                    title: "Clairière".into(),
                    image_prompt: "forest".into(),
                    dialogues: Vec::new(),
                    unlocks_quest: None,
                    unlock_announcement: None,
                    is_ending: false,
                    choices: vec![StoryChoice {
                        label: "Ouvrir la porte".into(),
                        image_prompt: None,
                        target_scene_id: "end".into(),
                        requires_quest: Some("q_key".into()),
                        forbids_quest: None,
                        locked_hint_text: Some("Il manque la clé".into()),
                    }],
                },
                StoryScene {
                    id: "end".into(),
                    title: "Trésor".into(),
                    image_prompt: "treasure".into(),
                    dialogues: Vec::new(),
                    unlocks_quest: Some("q_key".into()),
                    unlock_announcement: None,
                    is_ending: true,
                    choices: Vec::new(),
                },
            ],
        };

        let pack = FlamInteractivePackData {
            uuid: None,
            blueprint: bp,
            author: "Test".into(),
            cover_image: sample_img(),
            scenes: vec![
                FlamInteractiveSceneAsset {
                    scene_id: "start".into(),
                    image: sample_img(),
                    mp3_bytes: b"ID3sc0".to_vec(),
                },
                FlamInteractiveSceneAsset {
                    scene_id: "end".into(),
                    image: sample_img(),
                    mp3_bytes: b"ID3sc1".to_vec(),
                },
            ],
        };

        build_flam_interactive_pack(&tmp, &pack).unwrap();
        let file = File::open(&tmp).unwrap();
        let mut ar = ZipArchive::new(file).unwrap();

        let mut lua = String::new();
        ar.by_name("main.lua")
            .unwrap()
            .read_to_string(&mut lua)
            .unwrap();
        assert!(lua.contains("pcall(audio.load, 0,"));
        assert!(lua.contains("q_key"));
        assert!(lua.contains("function setup()"));
        assert!(!lua.contains("lv.timer.new"));
        assert!(ar.by_name("sounds/sc_0.mp3map").is_ok());
        assert!(ar.by_name("img/sc_1.lif").is_ok());
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn generates_valid_flam_mp3map() {
        let mut mp3 = vec![0u8; 73];
        mp3[0] = b'I';
        mp3[1] = b'D';
        mp3[2] = b'3';
        mp3[3] = 4;
        mp3[9] = 63;

        for _ in 0..80 {
            let mut frame = vec![0u8; 417];
            frame[0] = 0xFF;
            frame[1] = 0xFB;
            frame[2] = 0x90;
            frame[3] = 0x00;
            mp3.extend_from_slice(&frame);
        }

        let map = generate_mp3map(&mp3);
        let vals: Vec<u32> = map
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();

        assert_eq!(
            vals,
            vec![
                80 * 2304,
                73,
                0,
                73 + 39 * 417,
                89856,
                73 + 77 * 417,
                177408,
            ]
        );
    }
}

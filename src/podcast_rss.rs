//! Module de récupération automatique de podcasts jeunesse via flux RSS
//! et recherche Apple Podcasts FR (inspiré de `studio-pack-generator`).

use anyhow::Result;
use regex::Regex;
use reqwest::blocking::Client;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const DEFAULT_THEMES_STR: &str = "Mythologie & Dieux, Légende d'Arthur & Chevaliers, Princesses & Fées, Contes Classiques & du Monde, Aventures & Grands Romans, Noël & Halloween";

/// Découpe une chaîne de thèmes séparés par `,`, `;` ou retour à la ligne.
pub fn parse_theme_list(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = raw
        .split([',', ';', '\n'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if out.is_empty() {
        out = DEFAULT_THEMES_STR
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    out
}

/// Podcast jeunesse prédéfini avec flux RSS public vérifié.
#[derive(Clone, Copy)]
pub struct PresetPodcast {
    pub title: &'static str,
    pub author: &'static str,
    pub age: &'static str,
    pub feed_url: &'static str,
}

/// Catalogue prédéfini de 16 grands podcasts enfants français à flux RSS public direct.
pub const PRESET_KIDS_PODCASTS: &[PresetPodcast] = &[
    PresetPodcast {
        title: "Conte-moi l'aventure !",
        author: "Chérie FM",
        age: "6-10 ans",
        feed_url: "https://feeds.audiomeans.fr/feed/2634f188-47a0-48e1-b4ae-0ac360ed3ac3.xml",
    },
    PresetPodcast {
        title: "Les Maléfiques (Willy Rovelli)",
        author: "ICI / Radio France",
        age: "6-11 ans",
        feed_url: "https://radiofrance-podcast.net/podcast09/podcast_d86db6cb-1f64-4308-88f3-aaec93320341.xml",
    },
    PresetPodcast {
        title: "Les aventures de Tina",
        author: "France Inter",
        age: "7-12 ans",
        feed_url: "https://radiofrance-podcast.net/podcast09/35099478-7c72-4f9e-a6de-1b928400e9e5/podcast_42dc42b4-ea66-4bbb-98a8-747807cfe7bf.xml",
    },
    PresetPodcast {
        title: "Les Odyssées",
        author: "France Inter",
        age: "7-12 ans",
        feed_url: "https://radiofrance-podcast.net/podcast09/podcast_c361798b-d6e3-4282-ba0a-ebb051b9e424.xml",
    },
    PresetPodcast {
        title: "Une histoire et... Oli",
        author: "France Inter",
        age: "5-7 ans",
        feed_url: "https://radiofrance-podcast.net/podcast09/podcast_d555ed4e-dbe5-4908-912e-b3169f9ceede.xml",
    },
    PresetPodcast {
        title: "Bestioles",
        author: "France Inter / MNHN",
        age: "5-10 ans",
        feed_url: "https://radiofrance-podcast.net/podcast09/podcast_a80ecbd5-df3d-4c9d-bee7-4e3d9efc1974.xml",
    },
    PresetPodcast {
        title: "Encore une histoire",
        author: "Encore une histoire",
        age: "3-8 ans",
        feed_url: "https://feeds.acast.com/public/shows/670d1795df4dd6f896655670",
    },
    PresetPodcast {
        title: "Les P'tites Histoires",
        author: "Taleming",
        age: "6-10 ans",
        feed_url: "https://feeds.acast.com/public/shows/5b7989f2-e269-4dd2-94c0-752f7bbc687a",
    },
    PresetPodcast {
        title: "La grande histoire de Pomme d'Api",
        author: "Bayard",
        age: "3-7 ans",
        feed_url: "https://feed.ausha.co/B6r8OclKP6gn",
    },
    PresetPodcast {
        title: "Des histoires en musique",
        author: "Élodie Fondacci / Radio Classique",
        age: "4-10 ans",
        feed_url: "https://feeds.audiomeans.fr/feed/2f301d7e-7dd7-47de-9221-33caea88a5a4.xml",
    },
    PresetPodcast {
        title: "Quelle Histoire Présente",
        author: "Quelle Histoire",
        age: "6-12 ans",
        feed_url: "https://feeds.acast.com/public/shows/7d33ac6d-38cc-44d0-9b5a-8b1d98abf0fb",
    },
    PresetPodcast {
        title: "Petits Curieux",
        author: "Choses à Savoir",
        age: "7-12 ans",
        feed_url: "https://feeds.acast.com/public/shows/petits-curieux",
    },
    PresetPodcast {
        title: "Les Aventures de Tintin (années 60)",
        author: "INA",
        age: "7-12 ans",
        feed_url: "https://api.octopus.saooti.com/rss/playlist/504.rss?slug=podcasts.apple.com",
    },
    PresetPodcast {
        title: "Les histoires TaleMe",
        author: "Tale Me",
        age: "3-8 ans",
        feed_url: "https://feed.ausha.co/LgRQ5c3XEppV",
    },
    PresetPodcast {
        title: "Nuits Paisibles (histoires du soir)",
        author: "Jonathan Rouiller",
        age: "3-9 ans",
        feed_url: "https://feed.ausha.co/R6wYpi5naXkY",
    },
    PresetPodcast {
        title: "Contes classiques (Andersen, Perrault)",
        author: "LibriVox",
        age: "Domaine public",
        feed_url: "https://librivox.org/rss/3697",
    },
];

#[derive(Clone, Debug)]
pub struct PodcastSearchResult {
    pub title: String,
    pub author: String,
    #[allow(dead_code)]
    pub feed_url: String,
    #[allow(dead_code)]
    pub artwork_url: String,
    pub track_count: usize,
}

#[derive(Clone, Debug)]
pub struct PodcastEpisode {
    pub title: String,
    pub description: String,
    pub audio_url: String,
    pub image_url: String,
    pub pub_date: String,
    pub duration: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedEpisode {
    pub subfolder: Option<String>,
    pub filename: String,
    pub audio_url: String,
    pub image_url: String,
    pub display_title: String,
}

#[derive(Clone, Debug)]
pub struct PodcastFeed {
    pub title: String,
    pub author: String,
    #[allow(dead_code)]
    pub feed_url: String,
    #[allow(dead_code)]
    pub artwork_url: String,
    pub episodes: Vec<PodcastEpisode>,
}

fn build_client(timeout_secs: u64) -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) LuniiPackBuilder/1.0")
        .build()?)
}

/// Recherche des podcasts français via l'API publique Apple Podcasts (iTunes Search).
pub fn search_itunes_podcasts(query: &str) -> Result<Vec<PodcastSearchResult>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "https://itunes.apple.com/search?media=podcast&country=FR&entity=podcast&limit=12&term={}",
        urlencoding::encode(q)
    );
    let client = build_client(20)?;
    let resp = client.get(&url).send()?;
    if !resp.status().is_success() {
        anyhow::bail!("Apple Podcasts a répondu HTTP {}", resp.status());
    }
    let body = resp.text()?;
    let json: Value = serde_json::from_str(&body)?;
    let mut results = Vec::new();
    if let Some(arr) = json.get("results").and_then(|v| v.as_array()) {
        for item in arr {
            let feed_url = item
                .get("feedUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if feed_url.is_empty() {
                continue;
            }
            let title = item
                .get("collectionName")
                .and_then(|v| v.as_str())
                .unwrap_or("Podcast sans titre")
                .to_string();
            let author = item
                .get("artistName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let artwork_url = item
                .get("artworkUrl600")
                .or_else(|| item.get("artworkUrl100"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let track_count = item
                .get("trackCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            results.push(PodcastSearchResult {
                title,
                author,
                feed_url,
                artwork_url,
                track_count,
            });
        }
    }
    Ok(results)
}

fn decode_xml_entities(input: &str) -> String {
    let mut s = input
        .replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#X27;", "'")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");

    // Entités numériques décimales &#123;
    let re_dec = Regex::new(r"&#(\d+);").unwrap();
    s = re_dec
        .replace_all(&s, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps.get(0).unwrap().as_str().to_string())
        })
        .to_string();

    // Entités numériques hexadécimales &#x1F;
    let re_hex = Regex::new(r"&#[xX]([0-9a-fA-F]+);").unwrap();
    s = re_hex
        .replace_all(&s, |caps: &regex::Captures| {
            caps.get(1)
                .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps.get(0).unwrap().as_str().to_string())
        })
        .to_string();

    s
}

fn clean_xml_text(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        inner.trim()
    } else {
        trimmed
    };
    let decoded = decode_xml_entities(stripped);
    let re_tags = Regex::new(r"<[^>]+>").unwrap();
    re_tags
        .replace_all(&decoded, "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_tag_value(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(r"(?is)<{t}(?:\s[^>]*)?>(.*?)</{t}>", t = regex::escape(tag));
    let re = Regex::new(&pattern).ok()?;
    re.captures(xml)
        .and_then(|c| c.get(1))
        .map(|m| clean_xml_text(m.as_str()))
        .filter(|s| !s.is_empty())
}

/// Supprime les accents français et passe en minuscules pour des comparaisons robustes.
pub fn fold_french_accents(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.to_lowercase().chars() {
        match ch {
            'à' | 'â' | 'ä' | 'á' | 'ã' => out.push('a'),
            'è' | 'é' | 'ê' | 'ë' => out.push('e'),
            'ì' | 'î' | 'ï' | 'í' => out.push('i'),
            'ò' | 'ô' | 'ö' | 'ó' | 'õ' => out.push('o'),
            'ù' | 'û' | 'ü' | 'ú' => out.push('u'),
            'ç' => out.push('c'),
            'œ' => out.push_str("oe"),
            'æ' => out.push_str("ae"),
            'ÿ' | 'ý' => out.push('y'),
            '’' | '‘' => out.push('\''),
            '–' | '—' => out.push('-'),
            c => out.push(c),
        }
    }
    out
}

/// Retire en boucle les étiquettes éditoriales de réédition au début d'un titre
/// (ex: `COLLECTION LES GRANDES HÉROÏNES - `, `SPECIAL HALLOWEEN 2025 - `, `INEDIT - `).
pub fn strip_editorial_prefixes(raw: &str) -> String {
    let re_prefix = Regex::new(
        r"(?i)^(?:collection\s+[^\-–—:]+|sp[eé]cial\s+[^\-–—:]+|in[eé]dit(?:\s+[^\-–—:]+)?|rediff(?:usion)?|best\s*of|bonus)\s*[\-–—:]\s*",
    )
    .unwrap();
    let mut cur = raw.trim().to_string();
    for _ in 0..4 {
        let next = re_prefix.replace(&cur, "").trim().to_string();
        if next == cur || next.is_empty() {
            break;
        }
        cur = next;
    }
    cur
}

/// Normalise les numéros de partie en `partie 1/2/3` et génère une clé de dédoublonnage
/// canonique insensible aux accents, aux réétiquetages éditoriaux et aux suffixes `d'après ...`.
pub fn canonical_episode_dedup_key(raw_title: &str) -> String {
    let mut s = strip_editorial_prefixes(raw_title);
    let re_adapt_suffix = Regex::new(
        r"(?i)[\s,\-–—]+(?:d['’]apr[èe]s|inspir[eé]\s+d|adapt[eé]\s+d|le\s+spectacle\s+conte[\-\s]*moi).*$",
    )
    .unwrap();
    s = re_adapt_suffix.replace(&s, "").to_string();
    s = fold_french_accents(&s);

    let re_pt = Regex::new(r"\bpt\s*([1-9])\b").unwrap();
    s = re_pt.replace_all(&s, "partie $1").to_string();
    let re_ord1 = Regex::new(r"\b(?:premiere|1ere|1re)\s+partie\b").unwrap();
    let re_ord2 = Regex::new(r"\b(?:deuxieme|2eme|2e)\s+partie\b").unwrap();
    let re_ord3 = Regex::new(r"\b(?:troisieme|3eme|3e)\s+partie\b").unwrap();
    s = re_ord1.replace_all(&s, "partie 1").to_string();
    s = re_ord2.replace_all(&s, "partie 2").to_string();
    s = re_ord3.replace_all(&s, "partie 3").to_string();

    let re_frac = Regex::new(r"\(\s*(\d+)\s*/\s*\d+\s*\)").unwrap();
    s = re_frac.replace_all(&s, " partie $1").to_string();

    // Unifie singulier/pluriel léger sur "merveille(s)" et la ponctuation
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Nettoie un titre RSS pour obtenir un nom de fichier agréable et lisible sur FLAM.
pub fn clean_display_story_filename(raw_title: &str) -> String {
    let mut s = strip_editorial_prefixes(raw_title).replace(['–', '—'], "-");
    let re_adapt_suffix = Regex::new(
        r"(?i)[\s,\-]+(?:d['’]apr[èe]s|inspir[eé]\s+d|adapt[eé]\s+d|le\s+spectacle\s+conte[\-\s]*moi).*$",
    )
    .unwrap();
    s = re_adapt_suffix.replace(&s, "").trim().to_string();

    let re_pt = Regex::new(r"(?i)[\s,\(\[]*\bpt\s*([1-9])\b[\s\)\]]*").unwrap();
    s = re_pt.replace_all(&s, " - Partie $1").to_string();
    let re_part_paren = Regex::new(r"(?i)[\s,\-]*\(\s*(?:partie|part)\s*(\d+)\s*\)").unwrap();
    s = re_part_paren.replace_all(&s, " - Partie $1").to_string();
    let re_frac_paren = Regex::new(r"(?i)[\s,\-]*\(\s*(\d+)\s*/\s*\d+\s*\)").unwrap();
    s = re_frac_paren.replace_all(&s, " - Partie $1").to_string();
    let re_ord_part = Regex::new(
        r"(?i)[,\s\-]+(premi[èe]re|1[èe]re|1re)\s+partie\b",
    )
    .unwrap();
    s = re_ord_part.replace_all(&s, " - Partie 1").to_string();
    let re_ord2_part = Regex::new(
        r"(?i)[,\s\-]+(deuxi[èe]me|2[èe]me|2e)\s+partie\b",
    )
    .unwrap();
    s = re_ord2_part.replace_all(&s, " - Partie 2").to_string();
    let re_ord3_part = Regex::new(
        r"(?i)[,\s\-]+(troisi[èe]me|3[èe]me|3e)\s+partie\b",
    )
    .unwrap();
    s = re_ord3_part.replace_all(&s, " - Partie 3").to_string();
    let re_trail_part = Regex::new(r"(?i)\s*-\s*partie\s*(\d+)\s*$").unwrap();
    s = re_trail_part.replace_all(&s, " - Partie $1").to_string();

    let cleaned = sanitize_filename_part(&s);
    if cleaned.is_empty() {
        "Histoire".to_string()
    } else {
        cleaned
    }
}

fn story_base_without_part(clean_name: &str) -> String {
    let re_base = Regex::new(r"(?i)\s*-\s*partie\s+\d+\s*$").unwrap();
    fold_french_accents(&re_base.replace(clean_name, ""))
}

fn find_matching_theme(themes: &[String], hints: &[&str]) -> Option<String> {
    for theme in themes {
        let tf = fold_french_accents(theme);
        if hints.iter().any(|h| tf.contains(h)) {
            return Some(theme.clone());
        }
    }
    None
}

/// Classe hors-ligne un épisode dans l'un des thèmes fournis via des mots-clés français.
pub fn classify_theme_offline(title: &str, description: &str, themes: &[String]) -> String {
    if themes.is_empty() {
        return "Contes".to_string();
    }
    let hay = fold_french_accents(&format!("{} {}", title, description));

    let is_fetes = [
        "noel", "halloween", "santa claus", "hiver", "casse noisette", "casse-noisette",
        "enfants des neiges", "fantome", "canterville", "traineau", "michka", "sapin",
        "patins d'argent", "roi hiver",
    ]
    .iter()
    .any(|k| hay.contains(k));

    let is_mytho = [
        "mythologie", "grecque", "egyptienne", "nordique", "romaine", "athena", "persephone",
        "demeter", "gaia", "artemis", "hercule", "isis", "osiris", "skadi", "atalante",
        "seeland", "zeus", "odin", "thor", "deesse", "dieu", "dieux", "minotaure", "meduse",
        "ulysse", "odyssee", "amazon",
    ]
    .iter()
    .any(|k| hay.contains(k));

    let is_arthur = [
        "arthur", "perceval", "lancelot", "graal", "morgane", "viviane", "merlin",
        "chevalier", "table ronde", "blanchefleur", "excalibur", "robin des bois",
    ]
    .iter()
    .any(|k| hay.contains(k));

    let is_princess = [
        "princesse", "peau d'ane", "belle et la bete", "cendrillon", "raiponce",
        "blanche neige", "blanche-neige", "fee", "fees", "poucette", "sirene",
        "alvilda", "heroine", "reine", "douze princesses", "belle au bois",
    ]
    .iter()
    .any(|k| hay.contains(k));

    let is_contes = [
        "conte", "grimm", "perrault", "andersen", "mille et une nuits", "aladdin",
        "ali baba", "baba yaga", "chat botte", "hansel", "gretel", "tailleur",
        "soldat de plomb", "jack et le haricot", "rumpelstiltskin", "chinois",
        "japonais", "russe", "breton", "africaine", "coreen", "hassidique",
        "pansori", "quiroga", "lapin de velours", "cheval enchante", "tokoyo",
        "ntombi", "mulan",
    ]
    .iter()
    .any(|k| hay.contains(k));

    let is_aventure = [
        "roman", "jules verne", "arsene lupin", "mousquetaires", "d'artagnan",
        "livre de la jungle", "ile au tresor", "ile mysterieuse", "tom sawyer",
        "gulliver", "peter pan", "heidi", "sans famille", "guerre des boutons",
        "monde perdu", "nils holgersson", "pirate", "anne bonny", "annie oakley",
        "deux ans de vacances", "capitaine grant", "alice au pays", "vent dans les saules",
    ]
    .iter()
    .any(|k| hay.contains(k));

    if is_fetes {
        if let Some(t) = find_matching_theme(themes, &["noel", "halloween", "fete", "hiver", "saison"]) {
            return t;
        }
    }
    if is_arthur {
        if let Some(t) = find_matching_theme(themes, &["arthur", "chevalier", "table ronde", "medieval"]) {
            return t;
        }
    }
    if is_mytho {
        if let Some(t) = find_matching_theme(themes, &["mytho", "dieu", "legende", "antique"]) {
            return t;
        }
    }
    if is_princess {
        if let Some(t) = find_matching_theme(themes, &["princesse", "fee", "heroine", "magi"]) {
            return t;
        }
    }
    if is_aventure {
        if let Some(t) = find_matching_theme(themes, &["aventure", "roman", "epopee", "voyage"]) {
            return t;
        }
    }
    if is_contes {
        if let Some(t) = find_matching_theme(themes, &["conte", "monde", "merveille"]) {
            return t;
        }
    }

    find_matching_theme(themes, &["conte", "classique", "aventure"])
        .unwrap_or_else(|| themes[0].clone())
}

/// Organise les épisodes RSS par dossiers thématiques (IA Gemini Texte + fallback hors-ligne),
/// en gardant les parties d'une même histoire regroupées dans le même thème et dans l'ordre.
pub fn plan_episode_layout_by_themes(
    episodes: &[&PodcastEpisode],
    themes: &[String],
    ai_assignments: &HashMap<usize, String>,
) -> Vec<PlannedEpisode> {
    let mut rows: Vec<(String, String, String, &PodcastEpisode)> = Vec::with_capacity(episodes.len());
    for (idx, ep) in episodes.iter().enumerate() {
        let theme = ai_assignments
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| classify_theme_offline(&ep.title, &ep.description, themes));
        let clean_name = clean_display_story_filename(&ep.title);
        let base = story_base_without_part(&clean_name);
        rows.push((theme, base, clean_name, *ep));
    }

    // Aligne toutes les parties d'une même histoire sur le même thème
    let mut base_theme: HashMap<String, String> = HashMap::new();
    for (theme, base, _, _) in &rows {
        if !base.is_empty() {
            base_theme.entry(base.clone()).or_insert_with(|| theme.clone());
        }
    }
    for (theme, base, _, _) in &mut rows {
        if let Some(unified) = base_theme.get(base) {
            *theme = unified.clone();
        }
    }

    rows.sort_by(|a, b| {
        fold_french_accents(&a.0)
            .cmp(&fold_french_accents(&b.0))
            .then_with(|| fold_french_accents(&a.2).cmp(&fold_french_accents(&b.2)))
    });

    rows.into_iter()
        .map(|(theme, _, clean_name, ep)| {
            let subfolder = sanitize_filename_part(&theme);
            let filename = format!("{}.mp3", sanitize_filename_part(&clean_name));
            PlannedEpisode {
                subfolder: Some(subfolder),
                filename,
                audio_url: ep.audio_url.clone(),
                image_url: ep.image_url.clone(),
                display_title: clean_name,
            }
        })
        .collect()
}

/// Parse un flux RSS 2.0 XML en pur Rust.
pub fn parse_rss_xml(xml: &str, feed_url: &str) -> Result<PodcastFeed> {
    let re_item = Regex::new(r"(?is)<item(?:\s[^>]*)?>(.*?)</item>").unwrap();
    let re_enclosure = Regex::new(r#"(?is)<enclosure\b[^>]*\burl\s*=\s*["']([^"']+)["']"#).unwrap();
    let re_itunes_img =
        Regex::new(r#"(?is)<itunes:image\b[^>]*\bhref\s*=\s*["']([^"']+)["']"#).unwrap();
    let re_std_img = Regex::new(r"(?is)<image(?:\s[^>]*)?>.*?<url[^>]*>(.*?)</url>").unwrap();

    // Header = portion avant le premier <item>
    let header_xml = xml.find("<item").map(|i| &xml[..i]).unwrap_or(xml);
    let title = extract_tag_value(header_xml, "title").unwrap_or_else(|| "Podcast".to_string());
    let author = extract_tag_value(header_xml, "itunes:author")
        .or_else(|| extract_tag_value(header_xml, "author"))
        .unwrap_or_default();
    let artwork_url = re_itunes_img
        .captures(header_xml)
        .and_then(|c| c.get(1))
        .map(|m| decode_xml_entities(m.as_str().trim()))
        .or_else(|| {
            re_std_img
                .captures(header_xml)
                .and_then(|c| c.get(1))
                .map(|m| clean_xml_text(m.as_str()))
        })
        .unwrap_or_default();

    let re_media_thumb =
        Regex::new(r#"(?is)<media:thumbnail\b[^>]*\burl\s*=\s*["']([^"']+)["']"#).unwrap();
    let re_trailer = Regex::new(
        r"(?i)\b(revient\s+pour\s+une|est\s+de\s+retour\s+pour\s+une|bande[\-\s]*annonce|teaser)\b",
    )
    .unwrap();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut episodes = Vec::new();
    for cap in re_item.captures_iter(xml) {
        let item_xml = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let Some(enc_cap) = re_enclosure.captures(item_xml) else {
            continue;
        };
        let audio_url = decode_xml_entities(enc_cap.get(1).unwrap().as_str().trim());
        if audio_url.is_empty() {
            continue;
        }
        let ep_title =
            extract_tag_value(item_xml, "title").unwrap_or_else(|| "Épisode sans titre".into());
        if re_trailer.is_match(&ep_title) {
            continue;
        }
        let dedup_key = canonical_episode_dedup_key(&ep_title);
        if !seen_keys.insert(dedup_key) {
            continue;
        }
        let description = extract_tag_value(item_xml, "description")
            .map(|d| d.chars().take(260).collect::<String>())
            .unwrap_or_default();
        let image_url = re_itunes_img
            .captures(item_xml)
            .and_then(|c| c.get(1))
            .or_else(|| {
                re_media_thumb
                    .captures(item_xml)
                    .and_then(|c| c.get(1))
            })
            .map(|m| decode_xml_entities(m.as_str().trim()))
            .unwrap_or_default();
        let pub_date = extract_tag_value(item_xml, "pubDate")
            .map(|d| d.chars().take(16).collect::<String>())
            .unwrap_or_default();
        let duration = extract_tag_value(item_xml, "itunes:duration").unwrap_or_default();

        episodes.push(PodcastEpisode {
            title: ep_title,
            description,
            audio_url,
            image_url,
            pub_date,
            duration,
            selected: episodes.len() < 10,
        });
    }

    Ok(PodcastFeed {
        title,
        author,
        feed_url: feed_url.to_string(),
        artwork_url,
        episodes,
    })
}

/// Télécharge et parse un flux RSS depuis son URL.
pub fn fetch_rss_feed(feed_url: &str) -> Result<PodcastFeed> {
    let url = feed_url.trim();
    if url.is_empty() {
        anyhow::bail!("URL RSS vide");
    }
    let client = build_client(30)?;
    let resp = client.get(url).send()?;
    if !resp.status().is_success() {
        anyhow::bail!("Le flux RSS a répondu HTTP {}", resp.status());
    }
    let xml = resp.text()?;
    parse_rss_xml(&xml, url)
}

/// Nettoie un titre pour l'utiliser dans un nom de fichier/dossier Windows.
pub fn sanitize_filename_part(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = collapsed.chars().take(80).collect();
    let trimmed = truncated.trim_matches(|c: char| c == ' ' || c == '.');
    if trimmed.is_empty() {
        "episode".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_mp3_bytes(bytes: &[u8]) -> bool {
    (bytes.len() >= 3 && &bytes[..3] == b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
}

fn resolve_ffmpeg_bin() -> PathBuf {
    let bin_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join(bin_name);
            if p.exists() {
                return p;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let p = cwd.join(bin_name);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("ffmpeg")
}

fn write_audio_as_mp3(bytes: &[u8], dest_mp3: &Path) -> Result<()> {
    if is_mp3_bytes(bytes) {
        fs::write(dest_mp3, bytes)?;
        return Ok(());
    }

    let raw_tmp = dest_mp3.with_extension("raw.tmp");
    let out_tmp = dest_mp3.with_extension("conv.tmp.mp3");
    let _ = fs::remove_file(&raw_tmp);
    let _ = fs::remove_file(&out_tmp);
    fs::write(&raw_tmp, bytes)?;

    let mut cmd = Command::new(resolve_ffmpeg_bin());
    cmd.args(["-y", "-v", "error", "-i"])
        .arg(&raw_tmp)
        .args(["-vn", "-c:a", "libmp3lame", "-b:a", "128k"])
        .arg(&out_tmp);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    let status = cmd.status().map_err(|e| {
        let _ = fs::remove_file(&raw_tmp);
        anyhow::anyhow!("FFmpeg introuvable pour convertir l'audio M4A en MP3 : {}", e)
    });
    let _ = fs::remove_file(&raw_tmp);

    let status = status?;
    if !status.success() {
        let _ = fs::remove_file(&out_tmp);
        anyhow::bail!("FFmpeg a échoué (code {:?})", status.code());
    }
    let len = fs::metadata(&out_tmp).map(|m| m.len()).unwrap_or(0);
    if len < 4096 {
        let _ = fs::remove_file(&out_tmp);
        anyhow::bail!("Fichier MP3 converti trop petit ({} octets)", len);
    }
    fs::rename(&out_tmp, dest_mp3)?;
    Ok(())
}

pub fn parse_series_from_rss_title(title: &str) -> Option<(String, Option<u32>, String)> {
    let re_paren_series = Regex::new(
        r"(?i)^(?P<ep>.+?)\s*[\(\[]\s*(?P<series>[^()\[\]]+?)\s*[,;:\-–—]\s*(?:chapitre|chap\.?|ch\.?|épisode|episode|ép\.?|ep\.?|partie|part\.?|#)\s*(?P<num>\d{1,3})\s*[\)\]]\s*$",
    )
    .unwrap();
    if let Some(c) = re_paren_series.captures(title.trim()) {
        let re_leading_num = Regex::new(r"^\d{1,3}\s*[-–—.]\s*").unwrap();
        let series = c
            .name("series")
            .map(|m| {
                m.as_str()
                    .trim_matches(|ch: char| {
                        ch == ' ' || ch == '-' || ch == '–' || ch == '—' || ch == ':' || ch == ','
                    })
                    .to_string()
            })
            .unwrap_or_default();
        let ep_raw = c.name("ep").map(|m| m.as_str().trim()).unwrap_or("");
        let ep_clean = re_leading_num.replace(ep_raw, "").trim().to_string();
        let num = c.name("num").and_then(|m| m.as_str().parse::<u32>().ok());
        if series.chars().count() >= 3 && !ep_clean.is_empty() {
            if let Some(n) = num {
                return Some((series, Some(n), ep_clean));
            }
        }
    }

    let re_frac = Regex::new(
        r"^(?P<series>.+?)\s*[\(\[]?\s*(?P<num>\d{1,3})\s*/\s*(?P<tot>\d{1,3})\s*[\)\]]?\s*(?:[:\-–—]\s*(?P<ep>.*))?$",
    )
    .unwrap();
    if let Some(c) = re_frac.captures(title.trim()) {
        let num = c.name("num").and_then(|m| m.as_str().parse::<u32>().ok());
        let tot = c.name("tot").and_then(|m| m.as_str().parse::<u32>().ok());
        if let (Some(n), Some(t)) = (num, tot) {
            if t >= 2 && n >= 1 && n <= t {
                let series = c
                    .name("series")
                    .map(|m| m.as_str().trim_matches(|ch: char| ch == ' ' || ch == '-' || ch == '–' || ch == '—' || ch == ':').to_string())
                    .unwrap_or_default();
                let ep_raw = c.name("ep").map(|m| m.as_str().trim()).unwrap_or("");
                let ep_title = if ep_raw.is_empty() {
                    format!("Épisode {}", n)
                } else {
                    ep_raw.to_string()
                };
                if series.chars().count() >= 3 {
                    return Some((series, Some(n), ep_title));
                }
            }
        }
    }

    let re_ep = Regex::new(
        r"(?i)^(?P<series>.+?)\s*(?:[\-–—:,]\s*|\(\s*)(?:épisode|episode|ep\.?|partie|part|chapitre|ch\.?)\s*(?P<num>\d{1,3})\s*\)?\s*(?:[:\-–—]\s*(?P<ep>.*))?$",
    )
    .unwrap();
    if let Some(c) = re_ep.captures(title.trim()) {
        let series = c
            .name("series")
            .map(|m| m.as_str().trim_matches(|ch: char| ch == ' ' || ch == '-' || ch == '–' || ch == '—' || ch == ':' || ch == ',').to_string())
            .unwrap_or_default();
        let num = c.name("num").and_then(|m| m.as_str().parse::<u32>().ok());
        let ep_raw = c.name("ep").map(|m| m.as_str().trim()).unwrap_or("");
        let ep_title = if ep_raw.is_empty() {
            format!("Épisode {}", num.unwrap_or(1))
        } else {
            ep_raw.to_string()
        };
        if series.chars().count() >= 3 {
            return Some((series, num, ep_title));
        }
    }

    let re_word_part = Regex::new(
        r"(?i)^(?P<series>.+?)[,\s\-–—]+(?P<ord>première|premiere|1[èe]re|deuxième|deuxieme|2[èe]me|troisième|troisieme|3[èe]me)\s+partie\b.*$",
    )
    .unwrap();
    if let Some(c) = re_word_part.captures(title.trim()) {
        let series = c
            .name("series")
            .map(|m| m.as_str().trim_matches(|ch: char| ch == ' ' || ch == '-' || ch == '–' || ch == '—' || ch == ',' || ch == ':').to_string())
            .unwrap_or_default();
        let ord = c.name("ord").map(|m| m.as_str().to_lowercase()).unwrap_or_default();
        let num = if ord.starts_with('p') || ord.starts_with('1') {
            1
        } else if ord.starts_with('d') || ord.starts_with('2') {
            2
        } else {
            3
        };
        if series.chars().count() >= 3 {
            return Some((series, Some(num), format!("Partie {}", num)));
        }
    }

    None
}

fn split_common_prefix(title: &str) -> Option<(String, String)> {
    for sep in [" : ", " - ", " – ", " — "] {
        if let Some(pos) = title.find(sep) {
            let prefix = title[..pos].trim();
            let rest = title[pos + sep.len()..].trim();
            if prefix.chars().count() >= 4 && !rest.is_empty() {
                return Some((prefix.to_string(), rest.to_string()));
            }
        }
    }
    None
}

/// Organise automatiquement les épisodes RSS sélectionnés en sous-dossiers de séries/saisons
/// triés dans l'ordre (`01 → N`), à partir des vrais titres RSS (avant nettoyage Windows).
pub fn plan_episode_layout(episodes: &[&PodcastEpisode]) -> Vec<PlannedEpisode> {
    struct Entry<'a> {
        rss_idx: usize,
        ep: &'a PodcastEpisode,
        series_key: Option<String>,
        series_label: Option<String>,
        ep_num: Option<u32>,
        ep_title: String,
        explicit_pattern: bool,
    }

    let mut entries: Vec<Entry<'_>> = Vec::with_capacity(episodes.len());
    for (rss_idx, ep) in episodes.iter().enumerate() {
        if let Some((series, num, ep_title)) = parse_series_from_rss_title(&ep.title) {
            let key = series.to_lowercase();
            entries.push(Entry {
                rss_idx,
                ep,
                series_key: Some(key),
                series_label: Some(series),
                ep_num: num,
                ep_title,
                explicit_pattern: true,
            });
        } else {
            entries.push(Entry {
                rss_idx,
                ep,
                series_key: None,
                series_label: None,
                ep_num: None,
                ep_title: ep.title.clone(),
                explicit_pattern: false,
            });
        }
    }

    // Détecte un préfixe commun (avant " : " ou " - ") sur les épisodes non déjà appariés
    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();
    let unmatched_total = entries.iter().filter(|e| !e.explicit_pattern).count();
    for e in entries.iter().filter(|e| !e.explicit_pattern) {
        if let Some((pref, _)) = split_common_prefix(&e.ep.title) {
            *prefix_counts.entry(pref.to_lowercase()).or_insert(0) += 1;
        }
    }
    let total_entries = entries.len();
    for e in entries.iter_mut().filter(|e| !e.explicit_pattern) {
        if let Some((pref, rest)) = split_common_prefix(&e.ep.title) {
            let key = pref.to_lowercase();
            let count = prefix_counts.get(&key).copied().unwrap_or(0);
            if count >= 2 && !(unmatched_total == count && total_entries == count) {
                e.series_key = Some(key);
                e.series_label = Some(pref);
                e.ep_title = rest;
            }
        }
    }

    let mut series_counts: BTreeMap<String, usize> = BTreeMap::new();
    for e in &entries {
        if let Some(ref k) = e.series_key {
            *series_counts.entry(k.clone()).or_insert(0) += 1;
        }
    }

    let mut grouped: BTreeMap<String, Vec<&Entry<'_>>> = BTreeMap::new();
    let mut standalone: Vec<&Entry<'_>> = Vec::new();
    for e in &entries {
        if let Some(ref k) = e.series_key {
            if series_counts.get(k).copied().unwrap_or(0) >= 2 {
                grouped.entry(k.clone()).or_default().push(e);
                continue;
            }
        }
        standalone.push(e);
    }

    let mut planned = Vec::with_capacity(episodes.len());

    for (_, mut list) in grouped {
        let label = list
            .first()
            .and_then(|e| e.series_label.as_deref())
            .unwrap_or("Série");
        let subfolder = sanitize_filename_part(label);

        list.sort_by(|a, b| match (a.ep_num, b.ep_num) {
            (Some(na), Some(nb)) => na.cmp(&nb).then_with(|| b.rss_idx.cmp(&a.rss_idx)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.rss_idx.cmp(&a.rss_idx),
        });

        let max_num = list
            .iter()
            .filter_map(|e| e.ep_num)
            .max()
            .unwrap_or(list.len() as u32)
            .max(list.len() as u32);
        let pad = if max_num >= 100 { 3 } else { 2 };

        for (i, e) in list.iter().enumerate() {
            let num = e.ep_num.unwrap_or((i + 1) as u32);
            let clean_ep = sanitize_filename_part(&e.ep_title);
            let filename = format!("{:0width$} - {}.mp3", num, clean_ep, width = pad);
            planned.push(PlannedEpisode {
                subfolder: Some(subfolder.clone()),
                filename,
                audio_url: e.ep.audio_url.clone(),
                image_url: e.ep.image_url.clone(),
                display_title: e.ep_title.clone(),
            });
        }
    }

    // Épisodes indépendants : ordre chronologique (inverse de l'ordre RSS récent→ancien)
    standalone.sort_by(|a, b| b.rss_idx.cmp(&a.rss_idx));
    let standalone_pad = if standalone.len() >= 100 { 3 } else { 2 };
    for (i, e) in standalone.iter().enumerate() {
        let clean_ep = sanitize_filename_part(&e.ep.title);
        let filename = format!("{:0width$} - {}.mp3", i + 1, clean_ep, width = standalone_pad);
        planned.push(PlannedEpisode {
            subfolder: None,
            filename,
            audio_url: e.ep.audio_url.clone(),
            image_url: e.ep.image_url.clone(),
            display_title: e.ep.title.clone(),
        });
    }

    planned
}

/// Télécharge la jaquette (`cover.jpg`) et tous les épisodes cochés dans `output_dir`,
/// automatiquement regroupés par série/saison (par défaut) ou par thèmes si `theme_options` est fourni.
/// Retourne `(output_dir, nombre_episodes_disponibles)`.
#[allow(dead_code)]
pub fn download_selected_episodes(
    feed: &PodcastFeed,
    output_dir: &Path,
    on_progress: impl Fn(f32, String),
) -> Result<(PathBuf, usize)> {
    download_selected_episodes_with_options(feed, output_dir, None, on_progress)
}

pub fn download_selected_episodes_with_options(
    feed: &PodcastFeed,
    output_dir: &Path,
    theme_options: Option<(&[String], Option<&crate::gemini::GeminiConfig>)>,
    on_progress: impl Fn(f32, String),
) -> Result<(PathBuf, usize)> {
    fs::create_dir_all(output_dir)?;
    let client = build_client(120)?;

    // Téléchargement de la jaquette du podcast si absente
    if !feed.artwork_url.is_empty() {
        let cover_path = output_dir.join("cover.jpg");
        if !cover_path.exists() {
            on_progress(0.03, "Téléchargement de la jaquette...".into());
            if let Ok(resp) = client.get(&feed.artwork_url).send() {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes() {
                        if bytes.len() >= 1024 {
                            let _ = fs::write(&cover_path, &bytes);
                        }
                    }
                }
            }
        }
    }

    let selected: Vec<&PodcastEpisode> = feed.episodes.iter().filter(|e| e.selected).collect();
    if selected.is_empty() {
        anyhow::bail!("Aucun épisode sélectionné.");
    }

    let planned = if let Some((themes, gemini_opt)) = theme_options {
        let mut ai_map = HashMap::new();
        if let Some(cfg) = gemini_opt {
            if !cfg.api_key.trim().is_empty() {
                on_progress(0.04, "🧠 Classement thématique Gemini Texte...".into());
                let items: Vec<(usize, String)> = selected
                    .iter()
                    .enumerate()
                    .map(|(i, ep)| {
                        let desc_short: String = ep.description.chars().take(120).collect();
                        (i, format!("{} — {}", ep.title, desc_short))
                    })
                    .collect();
                match crate::gemini::classify_titles_into_themes(&client, cfg, &items, themes) {
                    Ok(m) => {
                        if !m.is_empty() {
                            on_progress(
                                0.05,
                                format!(
                                    "✨ Gemini Texte a classé {} / {} histoires par thèmes.",
                                    m.len(),
                                    selected.len()
                                ),
                            );
                        }
                        ai_map = m;
                    }
                    Err(e) => on_progress(
                        0.04,
                        format!("⚠️ Classement Gemini indisponible ({}) — fallback mots-clés hors-ligne.", e),
                    ),
                }
            }
        }
        plan_episode_layout_by_themes(&selected, themes, &ai_map)
    } else {
        plan_episode_layout(&selected)
    };
    let total = planned.len();
    let mut fetched_season_covers: HashSet<String> = HashSet::new();
    let mut ready_count = 0usize;

    for (idx, item) in planned.iter().enumerate() {
        let target_dir = if let Some(ref sub) = item.subfolder {
            let d = output_dir.join(sub);
            fs::create_dir_all(&d)?;
            if !item.image_url.is_empty() && !fetched_season_covers.contains(sub) {
                let season_cover = d.join("cover.jpg");
                fetched_season_covers.insert(sub.clone());
                if !season_cover.exists() {
                    if let Ok(resp) = client.get(&item.image_url).send() {
                        if resp.status().is_success() {
                            if let Ok(bytes) = resp.bytes() {
                                if bytes.len() >= 1024 {
                                    let _ = fs::write(&season_cover, &bytes);
                                }
                            }
                        }
                    }
                }
            }
            d
        } else {
            output_dir.to_path_buf()
        };

        let dest = target_dir.join(&item.filename);
        let pct = 0.05 + 0.92 * (idx as f32 / total as f32);

        if let Ok(meta) = fs::metadata(&dest) {
            if meta.len() >= 4096 {
                ready_count += 1;
                on_progress(
                    pct,
                    format!("Déjà présent ({}/{}) : {}", idx + 1, total, item.display_title),
                );
                continue;
            }
        }

        on_progress(
            pct,
            format!("Téléchargement ({}/{}) : {}", idx + 1, total, item.display_title),
        );
        let resp = client.get(&item.audio_url).send()?;
        if !resp.status().is_success() {
            on_progress(
                pct,
                format!("⚠️ HTTP {} sur : {}", resp.status(), item.display_title),
            );
            continue;
        }
        let bytes = resp.bytes()?;
        if bytes.len() >= 4096 {
            if let Err(e) = write_audio_as_mp3(&bytes, &dest) {
                on_progress(
                    pct,
                    format!(
                        "⚠️ Conversion MP3 échouée sur : {} ({})",
                        item.display_title, e
                    ),
                );
                continue;
            }
            ready_count += 1;
        }
    }

    on_progress(1.0, format!("{} épisode(s) prêt(s) dans {:?}", ready_count, output_dir));
    Ok((output_dir.to_path_buf(), ready_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss_with_cdata_and_enclosures() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
    <title><![CDATA[Conte-moi l'aventure &amp; cie]]></title>
    <itunes:author>Chérie FM</itunes:author>
    <itunes:image href="https://example.com/cover.jpg?a=1&amp;b=2" />
    <item>
      <title><![CDATA[Heidi &apos;le sommet&#39;]]></title>
      <enclosure url="https://example.com/ep1.mp3?token=1&amp;x=2" length="12345" type="audio/mpeg" />
      <pubDate>Mon, 01 Jan 2026 08:00:00 +0100</pubDate>
      <itunes:duration>08:42</itunes:duration>
    </item>
    <item>
      <title>Le Petit Prince</title>
      <enclosure url="https://example.com/ep2.mp3" type="audio/mpeg" />
      <itunes:duration>12:10</itunes:duration>
    </item>
  </channel>
</rss>"#;

        let feed = parse_rss_xml(sample, "https://example.com/rss").unwrap();
        assert_eq!(feed.title, "Conte-moi l'aventure & cie");
        assert_eq!(feed.author, "Chérie FM");
        assert_eq!(feed.artwork_url, "https://example.com/cover.jpg?a=1&b=2");
        assert_eq!(feed.episodes.len(), 2);
        assert_eq!(feed.episodes[0].title, "Heidi 'le sommet'");
        assert_eq!(
            feed.episodes[0].audio_url,
            "https://example.com/ep1.mp3?token=1&x=2"
        );
        assert_eq!(feed.episodes[0].duration, "08:42");
        assert!(feed.episodes[0].selected);
        assert_eq!(feed.episodes[1].title, "Le Petit Prince");
    }

    #[test]
    fn preset_list_has_valid_https_urls() {
        assert_eq!(PRESET_KIDS_PODCASTS.len(), 16);
        assert!(PRESET_KIDS_PODCASTS
            .iter()
            .any(|p| p.title == "Les aventures de Tina"));
        assert!(PRESET_KIDS_PODCASTS
            .iter()
            .any(|p| p.title == "Les Maléfiques (Willy Rovelli)"));
        for p in PRESET_KIDS_PODCASTS {
            assert!(!p.title.trim().is_empty());
            assert!(
                p.feed_url.starts_with("https://"),
                "URL invalide pour {}: {}",
                p.title,
                p.feed_url
            );
        }
    }

    #[test]
    fn detects_mp3_vs_m4a_magic_bytes() {
        assert!(is_mp3_bytes(b"ID3\x04\x00\x00\x00\x00\x00\x00"));
        assert!(is_mp3_bytes(&[0xFF, 0xFB, 0x90, 0x00]));
        assert!(!is_mp3_bytes(b"\x00\x00\x00\x18ftypM4A "));
    }

    #[test]
    fn deduplicates_duplicate_rss_titles() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
    <title>Tina</title>
    <item>
      <title>Tina et le serpent à plumes 1/10 : Le trésor</title>
      <itunes:image href="https://example.com/s1.jpg" />
      <enclosure url="https://example.com/a.mp3" type="audio/mpeg" />
    </item>
    <item>
      <title>  tina et le serpent à plumes 1/10 : le trésor  </title>
      <enclosure url="https://example.com/a_dup.mp3" type="audio/mpeg" />
    </item>
  </channel>
</rss>"#;
        let feed = parse_rss_xml(sample, "https://example.com/rss").unwrap();
        assert_eq!(feed.episodes.len(), 1);
        assert_eq!(feed.episodes[0].image_url, "https://example.com/s1.jpg");
    }

    #[test]
    fn groups_tina_and_tintin_episodes_into_sorted_seasons() {
        let e1 = PodcastEpisode {
            title: "Tina et le serpent à plumes 10/10 : Retour".into(),
            description: String::new(),
            audio_url: "u10".into(),
            image_url: String::new(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };
        let e2 = PodcastEpisode {
            title: "Tina et le serpent à plumes 1/10 : Le trésor".into(),
            description: String::new(),
            audio_url: "u1".into(),
            image_url: "img_tina".into(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };
        let e3 = PodcastEpisode {
            title: "Les Cigares du Pharaon - Épisode 2 : Le tombeau".into(),
            description: String::new(),
            audio_url: "t2".into(),
            image_url: String::new(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };
        let e4 = PodcastEpisode {
            title: "Les Cigares du Pharaon - Épisode 1 : La croisière".into(),
            description: String::new(),
            audio_url: "t1".into(),
            image_url: String::new(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };
        let refs = vec![&e1, &e2, &e3, &e4];
        let planned = plan_episode_layout(&refs);
        assert_eq!(planned.len(), 4);

        let tina: Vec<_> = planned
            .iter()
            .filter(|p| p.subfolder.as_deref() == Some("Tina et le serpent à plumes"))
            .collect();
        assert_eq!(tina.len(), 2);
        assert_eq!(tina[0].filename, "01 - Le trésor.mp3");
        assert_eq!(tina[1].filename, "10 - Retour.mp3");

        let tintin: Vec<_> = planned
            .iter()
            .filter(|p| p.subfolder.as_deref() == Some("Les Cigares du Pharaon"))
            .collect();
        assert_eq!(tintin.len(), 2);
        assert_eq!(tintin[0].filename, "01 - La croisière.mp3");
        assert_eq!(tintin[1].filename, "02 - Le tombeau.mp3");
    }

    #[test]
    fn deduplicates_cherie_fm_collection_relabels_and_skips_trailers() {
        let sample = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
    <title>Conte-moi l'aventure !</title>
    <item>
      <title>Conte-moi l'aventure revient pour une huitième saison inédite !</title>
      <enclosure url="https://example.com/trailer.mp3" type="audio/mpeg" />
    </item>
    <item>
      <title>COLLECTION LES GRANDES HÉROÏNES - De Gaïa a Athéna : la naissance des dieux - d'après la mythologie grecque</title>
      <enclosure url="https://example.com/gaia_new.mp3" type="audio/mpeg" />
    </item>
    <item>
      <title>De Gaïa à Athéna : la naissance des dieux - d’après la mythologie grecque</title>
      <enclosure url="https://example.com/gaia_old.mp3" type="audio/mpeg" />
    </item>
    <item>
      <title>Sans Famille (Partie 1) - d'après le roman d'Hector Malot</title>
      <enclosure url="https://example.com/sf1.mp3" type="audio/mpeg" />
    </item>
    <item>
      <title>Sans Famille (Partie 2) - d'après le roman d'Hector Malot</title>
      <enclosure url="https://example.com/sf2.mp3" type="audio/mpeg" />
    </item>
  </channel>
</rss>"#;
        let feed = parse_rss_xml(sample, "https://example.com/rss").unwrap();
        assert_eq!(feed.episodes.len(), 3);
        assert!(feed.episodes[0].title.contains("Gaïa"));
        assert!(feed.episodes[1].title.contains("Partie 1"));
        assert!(feed.episodes[2].title.contains("Partie 2"));
    }

    #[test]
    fn classifies_stories_into_themes_and_keeps_multiparts_together() {
        let themes = parse_theme_list(DEFAULT_THEMES_STR);
        let mk = |t: &str| PodcastEpisode {
            title: t.into(),
            description: String::new(),
            audio_url: "u".into(),
            image_url: String::new(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };
        let eps = [
            mk("Perséphone et Déméter - d'après la mythologie grecque"),
            mk("Perceval et le Graal - d'après la légende arthurienne"),
            mk("Peau d'âne - d'après le conte de Charles Perrault"),
            mk("Hansel et Gretel - d'après le conte des Frères Grimm"),
            mk("Le Noël de Michka"),
            mk("Heidi, deuxième partie - d'après le roman de Johanna Spiry"),
            mk("Heidi, première partie - d'après le roman de Johanna Spiry"),
        ];
        let refs: Vec<&PodcastEpisode> = eps.iter().collect();
        let planned = plan_episode_layout_by_themes(&refs, &themes, &HashMap::new());

        let find_sub = |needle: &str| {
            planned
                .iter()
                .find(|p| p.filename.contains(needle))
                .and_then(|p| p.subfolder.clone())
                .unwrap()
        };
        assert_eq!(find_sub("Perséphone"), "Mythologie & Dieux");
        assert_eq!(find_sub("Perceval"), "Légende d'Arthur & Chevaliers");
        assert_eq!(find_sub("Peau d'âne"), "Princesses & Fées");
        assert_eq!(find_sub("Hansel"), "Contes Classiques & du Monde");
        assert_eq!(find_sub("Michka"), "Noël & Halloween");
        assert_eq!(find_sub("Heidi - Partie 1"), "Aventures & Grands Romans");
        assert_eq!(find_sub("Heidi - Partie 2"), "Aventures & Grands Romans");
    }

    #[test]
    fn groups_harry_potter_parenthesized_books_and_pads_hundreds() {
        let mk = |t: &str| PodcastEpisode {
            title: t.into(),
            description: String::new(),
            audio_url: "u".into(),
            image_url: String::new(),
            pub_date: String::new(),
            duration: String::new(),
            selected: true,
        };

        let hp = [
            mk("Horace Slughorn (Harry Potter 6, chapitre 4)"),
            mk("L'autre ministre (Harry Potter 6, chapitre 1)"),
            mk("La deuxième guerre commence (Harry Potter 5, chapitre 38)"),
            mk("Dudley Détraqué (Harry Potter 5, chapitre 1)"),
            mk("06 - Rendez-vous sur la voie 9 3 4 (Harry Potter 1, chapitre 6)"),
            mk("05 - Le Chemin de Traverse (Harry Potter 1, chapitre 5)"),
        ];
        let refs: Vec<&PodcastEpisode> = hp.iter().collect();
        let planned = plan_episode_layout(&refs);

        let hp1: Vec<&PlannedEpisode> = planned
            .iter()
            .filter(|p| p.subfolder.as_deref() == Some("Harry Potter 1"))
            .collect();
        assert_eq!(hp1.len(), 2);
        assert_eq!(hp1[0].filename, "05 - Le Chemin de Traverse.mp3");
        assert_eq!(hp1[1].filename, "06 - Rendez-vous sur la voie 9 3 4.mp3");

        let hp5: Vec<&PlannedEpisode> = planned
            .iter()
            .filter(|p| p.subfolder.as_deref() == Some("Harry Potter 5"))
            .collect();
        assert_eq!(hp5.len(), 2);
        assert_eq!(hp5[0].filename, "01 - Dudley Détraqué.mp3");
        assert_eq!(hp5[1].filename, "38 - La deuxième guerre commence.mp3");

        let hp6: Vec<&PlannedEpisode> = planned
            .iter()
            .filter(|p| p.subfolder.as_deref() == Some("Harry Potter 6"))
            .collect();
        assert_eq!(hp6.len(), 2);
        assert_eq!(hp6[0].filename, "01 - L'autre ministre.mp3");
        assert_eq!(hp6[1].filename, "04 - Horace Slughorn.mp3");

        // >= 100 épisodes indépendants : padding sur 3 chiffres (001..105)
        let many: Vec<PodcastEpisode> = (1..=105)
            .rev()
            .map(|i| mk(&format!("Histoire indépendante {}", i)))
            .collect();
        let many_refs: Vec<&PodcastEpisode> = many.iter().collect();
        let many_planned = plan_episode_layout(&many_refs);
        assert_eq!(many_planned.len(), 105);
        assert!(many_planned[0].filename.starts_with("001 - "));
        assert!(many_planned[9].filename.starts_with("010 - "));
        assert!(many_planned[104].filename.starts_with("105 - "));
    }
}

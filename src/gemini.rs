use crate::story_engine::{StoryBlueprint, StoryGenRequest};
use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const INTERACTIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
pub const API_REVISION: &str = "2026-05-20";

pub const TEXT_MODELS: &[&str] = &[
    "gemini-4-hydrogen",
    "gemini-4-neon",
    "gemini-3.5-flash-lite",
];

pub const IMAGE_MODELS: &[&str] = &[
    "gemini-nano-banana-2.1",
    "gemini-3.1-flash-lite-image",
    "gemini-nano-banana-3",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GeminiConfig {
    pub api_key: String,
    pub text_model: String,
    pub image_model: String,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            api_key: std::env::var("GEMINI_API_KEY").unwrap_or_default(),
            text_model: TEXT_MODELS[0].to_string(),
            image_model: IMAGE_MODELS[0].to_string(),
        }
    }
}

impl GeminiConfig {
    fn config_path(app_root: &Path) -> std::path::PathBuf {
        app_root.join("gemini_config.json")
    }

    pub fn load(app_root: &Path) -> Self {
        let path = Self::config_path(app_root);
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<GeminiConfig>(&content) {
                if cfg.api_key.trim().is_empty() {
                    if let Ok(env_key) = std::env::var("GEMINI_API_KEY") {
                        cfg.api_key = env_key;
                    }
                }
                if !TEXT_MODELS.iter().any(|m| *m == cfg.text_model) {
                    cfg.text_model = TEXT_MODELS[0].to_string();
                }
                if !IMAGE_MODELS.iter().any(|m| *m == cfg.image_model) {
                    cfg.image_model = IMAGE_MODELS[0].to_string();
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self, app_root: &Path) -> Result<()> {
        let path = Self::config_path(app_root);
        let serialized = serde_json::to_string_pretty(self)?;
        fs::write(path, serialized)?;
        Ok(())
    }
}

pub fn story_blueprint_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "description": "Titre court et accrocheur de l'histoire en français." },
            "synopsis": { "type": "string", "description": "Résumé de 1 à 2 phrases en français." },
            "visual_style": { "type": "string", "description": "Style artistique anglais commun à toutes les illustrations (ex: warm children fairytale watercolor storybook, vibrant colors, crisp silhouettes)." },
            "cover_prompt": { "type": "string", "description": "Prompt anglais détaillé pour la couverture, sans texte ni lettres." },
            "characters": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "role": { "type": "string" },
                        "voice_profile": {
                            "type": "string",
                            "enum": ["narrator", "child", "woman", "man", "boy"]
                        }
                    },
                    "required": ["id", "name", "role", "voice_profile"]
                }
            },
            "quests": {
                "type": "array",
                "description": "Liste des quêtes ou objets clés à débloquer (IDs snake_case uniques).",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "description": { "type": "string" }
                    },
                    "required": ["id", "name", "description"]
                }
            },
            "start_scene_id": { "type": "string" },
            "scenes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string", "description": "Titre court de la scène (2 à 5 mots)." },
                        "image_prompt": { "type": "string", "description": "Prompt anglais descriptif pour l'illustration 4:3 de cette scène, sans texte ni lettres." },
                        "is_ending": { "type": "boolean" },
                        "unlocks_quest": { "type": "string", "description": "ID d'une quête débloquée en arrivant dans cette scène (optionnel, chaîne vide si aucune)." },
                        "unlock_announcement": { "type": "string", "description": "Courte phrase enthousiaste lue par le narrateur quand la quête est débloquée." },
                        "dialogues": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "speaker_id": { "type": "string" },
                                    "text": { "type": "string" }
                                },
                                "required": ["speaker_id", "text"]
                            }
                        },
                        "choices": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": { "type": "string", "description": "Libellé court de 2 à 6 mots, facile à écouter." },
                                    "image_prompt": { "type": "string", "description": "Prompt anglais optionnel pour ce choix." },
                                    "target_scene_id": { "type": "string" },
                                    "requires_quest": { "type": "string", "description": "ID de quête requise pour débloquer ce choix (optionnel)." },
                                    "forbids_quest": { "type": "string", "description": "ID de quête qui masque ce choix une fois accomplie pour éviter de boucler (optionnel)." },
                                    "locked_hint_text": { "type": "string", "description": "Message audio bienveillant si l'enfant essaie ce choix avant d'avoir la quête requise." }
                                },
                                "required": ["label", "target_scene_id"]
                            }
                        }
                    },
                    "required": ["id", "title", "image_prompt", "is_ending", "dialogues", "choices"]
                }
            }
        },
        "required": [
            "title",
            "synopsis",
            "visual_style",
            "cover_prompt",
            "characters",
            "quests",
            "start_scene_id",
            "scenes"
        ]
    })
}

pub fn extract_text_from_interaction(json_val: &Value) -> Result<String> {
    let steps = json_val
        .get("steps")
        .and_then(|s| s.as_array())
        .context("Réponse Gemini invalide : champ 'steps' manquant.")?;

    let mut texts = Vec::new();
    for step in steps {
        if step.get("type").and_then(|t| t.as_str()) != Some("model_output") {
            continue;
        }
        if let Some(content) = step.get("content").and_then(|c| c.as_array()) {
            for item in content {
                if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                    if let Some(txt) = item.get("text").and_then(|t| t.as_str()) {
                        texts.push(txt);
                    }
                }
            }
        }
    }

    if texts.is_empty() {
        bail!("La réponse Gemini ne contient aucun texte de sortie.");
    }
    Ok(texts.join(""))
}

pub fn extract_image_from_interaction(json_val: &Value) -> Result<Vec<u8>> {
    let steps = json_val
        .get("steps")
        .and_then(|s| s.as_array())
        .context("Réponse Gemini image invalide : champ 'steps' manquant.")?;

    for step in steps.iter().rev() {
        if step.get("type").and_then(|t| t.as_str()) != Some("model_output") {
            continue;
        }
        if let Some(content) = step.get("content").and_then(|c| c.as_array()) {
            for item in content.iter().rev() {
                if item.get("type").and_then(|t| t.as_str()) == Some("image") {
                    if let Some(data_b64) = item.get("data").and_then(|d| d.as_str()) {
                        let bytes = BASE64_STANDARD
                            .decode(data_b64.trim())
                            .context("Décodage base64 de l'image Gemini impossible.")?;
                        if !bytes.is_empty() {
                            return Ok(bytes);
                        }
                    }
                }
            }
        }
    }

    bail!("La réponse Gemini ne contient aucune image générée.");
}

fn strip_markdown_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        rest.trim().strip_suffix("```").map(|s| s.trim()).unwrap_or(rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest.trim().strip_suffix("```").map(|s| s.trim()).unwrap_or(rest.trim())
    } else {
        trimmed
    }
}

pub fn generate_interactive_story(
    client: &Client,
    cfg: &GeminiConfig,
    req: &StoryGenRequest,
) -> Result<StoryBlueprint> {
    if cfg.api_key.trim().is_empty() {
        bail!("Clé API Gemini manquante. Renseigne-la dans l'onglet 'Histoire Interactive IA'.");
    }

    let system_instruction = r#"Tu es un scénariste jeunesse expert pour des histoires audio interactives de style livre-jeu officiel Lunii FLAM.
Règles impératives :
1. Écris l'histoire, les titres, les dialogues et les choix en français naturel, chaleureux, captivant et adapté à la tranche d'âge demandée (sans aucune violence choquante).
2. Crée un narrateur ("narrator") et 2 à 4 personnages attachants avec des voice_profile variés parmi : "narrator", "child", "woman", "man", "boy".
3. Chaque scène contient 3 à 7 répliques vivantes et courtes dans `dialogues` (parfaites pour être jouées en audio multi-voix).
4. Conçois un vrai jeu d'aventure avec quêtes/objets à débloquer :
   - Crée exactement le nombre de quêtes demandé dans `quests` (IDs courts en snake_case, ex: "cle_doree").
   - Place un lieu central (hub) ou des embranchements qui permettent d'aller récupérer les objets/indices.
   - Sur la scène où l'objet/quête est obtenu, renseigne `unlocks_quest` et une courte phrase enthousiaste dans `unlock_announcement`.
   - Utilise `requires_quest` sur au moins un choix majeur menant vers la suite ou une fin secrète, ET fournis toujours un `locked_hint_text` bienveillant quand l'enfant essaie trop tôt.
   - Utilise `forbids_quest` sur les choix de recherche d'un objet déjà obtenu pour éviter de boucler inutilement.
   - Assure-toi que chaque choix non-verrouillé a un `target_scene_id` existant et qu'aucune quête ne soit bloquée.
5. Prévois 2 à 3 fins différentes (`is_ending: true`, `choices: []`).
6. Rédige `visual_style`, `cover_prompt` et tous les `image_prompt` en ANGLAIS, descriptifs, colorés, sujet centré, fort contraste, SANS AUCUN texte ni lettres ni bulles dans l'image.
7. Les `label` de choix doivent être courts (2 à 6 mots).
8. Renvoie strictement un objet JSON conforme au schéma fourni."#;

    let user_prompt = format!(
        "Crée une histoire interactive complète pour enfants à partir de cette idée :\n\"{}\"\n\nParamètres :\n- Tranche d'âge : {}\n- Nombre exact de quêtes/objets à débloquer : {}\n- Nombre approximatif de scènes : {}",
        req.prompt.trim(),
        req.age_group,
        req.num_quests.clamp(1, 3),
        req.target_scenes.clamp(5, 16)
    );

    let thinking_level = if cfg.text_model == "gemini-3.5-flash-lite" {
        "minimal"
    } else {
        "low"
    };
    let body = json!({
        "model": cfg.text_model,
        "store": false,
        "system_instruction": system_instruction,
        "input": user_prompt,
        "generation_config": {
            "thinking_level": thinking_level
        },
        "response_format": {
            "type": "text",
            "mime_type": "application/json",
            "schema": story_blueprint_json_schema()
        }
    });

    let resp = client
        .post(INTERACTIONS_URL)
        .header("x-goog-api-key", cfg.api_key.trim())
        .header("Content-Type", "application/json")
        .header("Api-Revision", API_REVISION)
        .body(serde_json::to_string(&body)?)
        .send()
        .context("Impossible de contacter l'API Gemini (scénario).")?;

    let status = resp.status();
    let resp_text = resp.text().unwrap_or_default();
    if !status.is_success() {
        bail!("Erreur API Gemini HTTP {} : {}", status, resp_text.chars().take(400).collect::<String>());
    }

    let json_val: Value =
        serde_json::from_str(&resp_text).context("Réponse JSON invalide de l'API Gemini.")?;
    let raw_text = extract_text_from_interaction(&json_val)?;
    let clean_json = strip_markdown_fences(&raw_text);

    let bp: StoryBlueprint = serde_json::from_str(clean_json).with_context(|| {
        format!(
            "Impossible de désérialiser le scénario JSON généré par Gemini (extrait: {}).",
            clean_json.chars().take(250).collect::<String>()
        )
    })?;

    Ok(bp)
}

pub fn generate_image(
    client: &Client,
    api_key: &str,
    model: &str,
    prompt: &str,
    aspect_ratio: &str,
) -> Result<Vec<u8>> {
    if api_key.trim().is_empty() {
        bail!("Clé API Gemini manquante pour la génération d'image.");
    }

    let body = json!({
        "model": model,
        "store": false,
        "input": [
            { "type": "text", "text": prompt }
        ],
        "response_modalities": ["image"],
        "response_format": {
            "type": "image",
            "aspect_ratio": aspect_ratio
        }
    });

    let resp = client
        .post(INTERACTIONS_URL)
        .header("x-goog-api-key", api_key.trim())
        .header("Content-Type", "application/json")
        .header("Api-Revision", API_REVISION)
        .body(serde_json::to_string(&body)?)
        .send()
        .context("Impossible de contacter l'API Gemini (image).")?;

    let status = resp.status();
    let resp_text = resp.text().unwrap_or_default();
    if !status.is_success() {
        bail!("Erreur Gemini image HTTP {} : {}", status, resp_text.chars().take(400).collect::<String>());
    }

    let json_val: Value =
        serde_json::from_str(&resp_text).context("Réponse JSON image invalide de l'API Gemini.")?;
    extract_image_from_interaction(&json_val)
}

/// Classe automatiquement des histoires enfant dans des thèmes fournis via Gemini Texte
/// (traitement par lots de 80, compatible Free Tier).
pub fn classify_titles_into_themes(
    client: &Client,
    cfg: &GeminiConfig,
    items: &[(usize, String)],
    themes: &[String],
) -> Result<HashMap<usize, String>> {
    let mut result = HashMap::new();
    if cfg.api_key.trim().is_empty() || items.is_empty() || themes.is_empty() {
        return Ok(result);
    }

    let schema = json!({
        "type": "object",
        "properties": {
            "assignments": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "theme": { "type": "string", "enum": themes }
                    },
                    "required": ["id", "theme"]
                }
            }
        },
        "required": ["assignments"]
    });

    let system_instruction = r#"Tu es un bibliothécaire jeunesse expert.
Classe chaque histoire dans EXACTEMENT une des catégories autorisées.
Règles :
- Utilise le titre et l'indice fourni (auteur, origine, mythologie, fête, etc.).
- Place impérativement toutes les parties d'une même histoire (Partie 1, Partie 2, PT1, PT2, 1/2, 2/2...) dans la MÊME catégorie.
- Ne crée aucune nouvelle catégorie : choisis strictement dans la liste autorisée.
- Renvoie strictement le JSON conforme au schéma fourni."#;

    let candidates: Vec<(&str, &str)> = if cfg.text_model == "gemini-3.5-flash-lite" {
        vec![("gemini-3.5-flash-lite", "minimal")]
    } else {
        vec![
            ("gemini-3.5-flash-lite", "minimal"),
            (cfg.text_model.as_str(), "low"),
        ]
    };

    for chunk in items.chunks(50) {
        let mut listing = String::new();
        for (id, text) in chunk {
            listing.push_str(&format!("[{}] {}\n", id, text.replace('\n', " ")));
        }
        let user_prompt = format!(
            "Catégories autorisées : {}\n\nClasse les histoires suivantes :\n{}",
            themes.join(" | "),
            listing
        );

        let mut last_err: Option<anyhow::Error> = None;
        let mut chunk_ok = false;

        for &(model_name, thinking_level) in &candidates {
            let body = json!({
                "model": model_name,
                "store": false,
                "system_instruction": system_instruction,
                "input": user_prompt,
                "generation_config": {
                    "thinking_level": thinking_level
                },
                "response_format": {
                    "type": "text",
                    "mime_type": "application/json",
                    "schema": schema
                }
            });

            let resp = match client
                .post(INTERACTIONS_URL)
                .header("x-goog-api-key", cfg.api_key.trim())
                .header("Content-Type", "application/json")
                .header("Api-Revision", API_REVISION)
                .body(serde_json::to_string(&body)?)
                .send()
            {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("{} ({})", model_name, e));
                    continue;
                }
            };

            let status = resp.status();
            let resp_text = resp.text().unwrap_or_default();
            if !status.is_success() {
                last_err = Some(anyhow::anyhow!(
                    "Erreur Gemini {} HTTP {} : {}",
                    model_name,
                    status,
                    resp_text.chars().take(300).collect::<String>()
                ));
                continue;
            }

            let json_val: Value = match serde_json::from_str(&resp_text) {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("Réponse JSON invalide ({}) : {}", model_name, e));
                    continue;
                }
            };
            let raw_text = match extract_text_from_interaction(&json_val) {
                Ok(t) => t,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let clean_json = strip_markdown_fences(&raw_text);
            let parsed: Value = match serde_json::from_str(clean_json) {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(anyhow::anyhow!("JSON classement invalide ({}) : {}", model_name, e));
                    continue;
                }
            };

            if let Some(arr) = parsed.get("assignments").and_then(|v| v.as_array()) {
                for entry in arr {
                    let id_opt = entry.get("id").and_then(|v| v.as_u64()).map(|n| n as usize);
                    let theme_opt = entry.get("theme").and_then(|v| v.as_str());
                    if let (Some(id), Some(theme)) = (id_opt, theme_opt) {
                        if let Some(matched) = themes.iter().find(|t| t.eq_ignore_ascii_case(theme.trim())) {
                            result.insert(id, matched.clone());
                        }
                    }
                }
            }
            chunk_ok = true;
            break;
        }

        if !chunk_ok {
            if let Some(err) = last_err {
                return Err(err);
            }
            bail!("Impossible de classer ce lot d'histoires avec Gemini.");
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_text_from_interactions_response() {
        let payload = json!({
            "id": "v1_test",
            "status": "completed",
            "steps": [
                {
                    "type": "model_output",
                    "content": [
                        { "type": "text", "text": "{\"hello\":\"world\"}" }
                    ]
                }
            ]
        });
        assert_eq!(
            extract_text_from_interaction(&payload).unwrap(),
            "{\"hello\":\"world\"}"
        );
    }

    #[test]
    fn extracts_image_from_interactions_response() {
        let raw = b"fake-png-bytes";
        let b64 = BASE64_STANDARD.encode(raw);
        let payload = json!({
            "id": "v1_img",
            "status": "completed",
            "steps": [
                {
                    "type": "model_output",
                    "content": [
                        { "type": "text", "text": "Voici l'image." },
                        { "type": "image", "mime_type": "image/png", "data": b64 }
                    ]
                }
            ]
        });
        assert_eq!(extract_image_from_interaction(&payload).unwrap(), raw);
    }
}

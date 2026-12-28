use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

// ============================================================================
// Structures STUdio v1 partagées
// ============================================================================

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryPack {
    pub format: String,
    pub title: String,
    pub version: u32,
    pub description: String,
    pub stage_nodes: Vec<StageNode>,
    pub action_nodes: Vec<ActionNode>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageNode {
    pub uuid: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub name: String,
    pub position: Position,
    pub image: Option<String>,
    pub audio: Option<String>,
    pub ok_transition: Option<Transition>,
    pub home_transition: Option<Transition>,
    pub control_settings: ControlSettings,
    pub square_one: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionNode {
    pub id: String,
    pub name: String,
    pub position: Position,
    pub options: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transition {
    pub action_node: String,
    pub option_index: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ControlSettings {
    pub wheel: bool,
    pub ok: bool,
    pub home: bool,
    pub pause: bool,
    pub autoplay: bool,
}

pub struct AssetEntry {
    pub zip_filename: String,
    pub data: Vec<u8>,
}

// ============================================================================
// Modèle d'histoire interactive (StoryBlueprint)
// ============================================================================

#[derive(Clone, Debug)]
pub struct StoryGenRequest {
    pub prompt: String,
    pub age_group: String,
    pub num_quests: usize,
    pub target_scenes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoryCharacter {
    pub id: String,
    pub name: String,
    pub role: String,
    pub voice_profile: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoryQuest {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogueLine {
    pub speaker_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoryChoice {
    pub label: String,
    #[serde(default)]
    pub image_prompt: Option<String>,
    pub target_scene_id: String,
    #[serde(default)]
    pub requires_quest: Option<String>,
    #[serde(default)]
    pub forbids_quest: Option<String>,
    #[serde(default)]
    pub locked_hint_text: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoryScene {
    pub id: String,
    pub title: String,
    pub image_prompt: String,
    #[serde(default)]
    pub is_ending: bool,
    #[serde(default)]
    pub unlocks_quest: Option<String>,
    #[serde(default)]
    pub unlock_announcement: Option<String>,
    pub dialogues: Vec<DialogueLine>,
    #[serde(default)]
    pub choices: Vec<StoryChoice>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoryBlueprint {
    pub title: String,
    pub synopsis: String,
    pub visual_style: String,
    pub cover_prompt: String,
    pub characters: Vec<StoryCharacter>,
    #[serde(default)]
    pub quests: Vec<StoryQuest>,
    pub start_scene_id: String,
    pub scenes: Vec<StoryScene>,
}

// ============================================================================
// Validation & réparation automatique
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct ValidationReport {
    pub reachable_scenes: usize,
    pub compiled_states: usize,
    pub endings_count: usize,
    pub unlockable_quests: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

fn quest_bit_map(quests: &[StoryQuest]) -> BTreeMap<String, u8> {
    let mut map = BTreeMap::new();
    for (i, q) in quests.iter().take(4).enumerate() {
        map.insert(q.id.clone(), 1u8 << i);
    }
    map
}

fn normalize_opt_str(opt: &mut Option<String>) {
    if let Some(val) = opt.as_ref() {
        if val.trim().is_empty() {
            *opt = None;
        }
    }
}

fn active_choice_indices(
    scene: &StoryScene,
    mask: u8,
    qmap: &BTreeMap<String, u8>,
) -> Vec<usize> {
    let mut strict = Vec::new();
    let mut relaxed = Vec::new();

    for (idx, choice) in scene.choices.iter().enumerate() {
        let req_ok = match choice.requires_quest.as_deref() {
            Some(qid) => match qmap.get(qid) {
                Some(&bit) => (mask & bit) != 0,
                None => true,
            },
            None => true,
        };
        if !req_ok {
            continue;
        }
        relaxed.push(idx);

        let forb_ok = match choice.forbids_quest.as_deref() {
            Some(qid) => match qmap.get(qid) {
                Some(&bit) => (mask & bit) == 0,
                None => true,
            },
            None => true,
        };
        if forb_ok {
            strict.push(idx);
        }
    }

    if !strict.is_empty() {
        strict
    } else {
        relaxed
    }
}

pub fn validate_and_repair_blueprint(bp: &mut StoryBlueprint) -> ValidationReport {
    let mut report = ValidationReport::default();

    if bp.scenes.is_empty() {
        report.errors.push("Aucune scène générée dans le scénario.".to_string());
        return report;
    }

    if bp.quests.len() > 4 {
        report.warnings.push(format!(
            "Trop de quêtes ({}) : limité à 4 pour garder un graphe STUdio compact.",
            bp.quests.len()
        ));
        bp.quests.truncate(4);
    }

    if bp.characters.is_empty() {
        bp.characters.push(StoryCharacter {
            id: "narrator".to_string(),
            name: "Narrateur".to_string(),
            role: "Conteur de l'aventure".to_string(),
            voice_profile: "narrator".to_string(),
        });
        report
            .warnings
            .push("Aucun personnage défini : ajout d'un Narrateur par défaut.".to_string());
    }

    // Normalisation des identifiants de scènes & détection du départ
    let scene_ids: BTreeSet<String> = bp.scenes.iter().map(|s| s.id.clone()).collect();
    if !scene_ids.contains(&bp.start_scene_id) {
        let fallback = bp.scenes[0].id.clone();
        report.warnings.push(format!(
            "Scène de départ '{}' introuvable : remplacée par '{}'.",
            bp.start_scene_id, fallback
        ));
        bp.start_scene_id = fallback;
    }

    let valid_quest_ids: BTreeSet<String> = bp.quests.iter().map(|q| q.id.clone()).collect();

    for scene in &mut bp.scenes {
        normalize_opt_str(&mut scene.unlocks_quest);
        normalize_opt_str(&mut scene.unlock_announcement);

        if let Some(qid) = scene.unlocks_quest.clone() {
            if !valid_quest_ids.contains(&qid) {
                report.warnings.push(format!(
                    "Scène '{}' : quête inconnue '{}' ignorée (unlocks_quest).",
                    scene.id, qid
                ));
                scene.unlocks_quest = None;
            }
        }

        let mut kept_choices = Vec::new();
        for mut choice in scene.choices.drain(..) {
            normalize_opt_str(&mut choice.requires_quest);
            normalize_opt_str(&mut choice.forbids_quest);
            normalize_opt_str(&mut choice.locked_hint_text);
            normalize_opt_str(&mut choice.image_prompt);

            if !scene_ids.contains(&choice.target_scene_id) {
                report.warnings.push(format!(
                    "Scène '{}' : choix '{}' supprimé (cible '{}' introuvable).",
                    scene.id, choice.label, choice.target_scene_id
                ));
                continue;
            }

            if let Some(qid) = choice.requires_quest.clone() {
                if !valid_quest_ids.contains(&qid) {
                    report.warnings.push(format!(
                        "Scène '{}' / choix '{}' : quête requise inconnue '{}' ignorée.",
                        scene.id, choice.label, qid
                    ));
                    choice.requires_quest = None;
                }
            }

            if let Some(qid) = choice.forbids_quest.clone() {
                if !valid_quest_ids.contains(&qid) {
                    report.warnings.push(format!(
                        "Scène '{}' / choix '{}' : quête interdite inconnue '{}' ignorée.",
                        scene.id, choice.label, qid
                    ));
                    choice.forbids_quest = None;
                }
            }

            kept_choices.push(choice);
        }
        scene.choices = kept_choices;

        if !scene.is_ending && scene.choices.is_empty() {
            scene.is_ending = true;
            report.warnings.push(format!(
                "Scène '{}' sans choix valide : marquée automatiquement comme fin.",
                scene.id
            ));
        }
    }

    // BFS sur l'espace d'états (scene_id, quest_mask)
    let scene_map: BTreeMap<String, &StoryScene> =
        bp.scenes.iter().map(|s| (s.id.clone(), s)).collect();
    let qmap = quest_bit_map(&bp.quests);

    let mut visited_states: BTreeSet<(String, u8)> = BTreeSet::new();
    let mut reachable_scenes: BTreeSet<String> = BTreeSet::new();
    let mut unlocked_quests: BTreeSet<String> = BTreeSet::new();
    let mut ending_scenes: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();

    queue.push_back((bp.start_scene_id.clone(), 0));
    visited_states.insert((bp.start_scene_id.clone(), 0));

    while let Some((sid, mask)) = queue.pop_front() {
        let Some(scene) = scene_map.get(&sid) else {
            continue;
        };
        reachable_scenes.insert(sid.clone());

        let mut next_mask = mask;
        if let Some(qid) = scene.unlocks_quest.as_deref() {
            if let Some(&bit) = qmap.get(qid) {
                if (next_mask & bit) == 0 {
                    next_mask |= bit;
                    unlocked_quests.insert(qid.to_string());
                }
            }
        }

        if scene.is_ending {
            ending_scenes.insert(sid.clone());
            continue;
        }

        let active = active_choice_indices(scene, next_mask, &qmap);
        if active.is_empty() {
            report.warnings.push(format!(
                "Scène '{}' (état quêtes {:b}) : aucun choix actif, retour au départ autorisé.",
                scene.id, next_mask
            ));
            continue;
        }

        for idx in active {
            let target = &scene.choices[idx].target_scene_id;
            let state = (target.clone(), next_mask);
            if visited_states.insert(state.clone()) {
                queue.push_back(state);
            }
        }
    }

    report.reachable_scenes = reachable_scenes.len();
    report.compiled_states = visited_states.len();
    report.endings_count = ending_scenes.len();
    report.unlockable_quests = unlocked_quests.into_iter().collect();

    if report.endings_count == 0 {
        report.warnings.push(
            "Aucune fin explicite atteignable : l'histoire peut boucler indéfiniment.".to_string(),
        );
    }

    for q in &bp.quests {
        if !report.unlockable_quests.iter().any(|id| id == &q.id) {
            report.warnings.push(format!(
                "La quête '{}' ({}) ne semble pas atteignable depuis le départ.",
                q.name, q.id
            ));
        }
    }

    report
}

// ============================================================================
// Compilateur STUdio v1 avec expansion d'états bitmask (déduplication assets)
// ============================================================================

pub struct CompiledStoryAssets {
    pub cover_image: String,
    pub cover_tts: String,
    pub replay_image: String,
    pub replay_tts: String,
    pub scene_images: BTreeMap<String, String>,
    pub scene_audios: BTreeMap<String, String>,
    pub choice_images: BTreeMap<(String, usize), String>,
    pub choice_tts: BTreeMap<(String, usize), String>,
    pub locked_choice_images: BTreeMap<(String, usize), String>,
    pub locked_choice_tts: BTreeMap<(String, usize), String>,
    pub locked_hint_audios: BTreeMap<(String, usize), String>,
}

pub fn compile_blueprint_to_studio_pack(
    bp: &StoryBlueprint,
    assets: &CompiledStoryAssets,
) -> Result<StoryPack> {
    if bp.scenes.is_empty() {
        bail!("Impossible de compiler un scénario sans aucune scène.");
    }

    let scene_map: BTreeMap<String, &StoryScene> =
        bp.scenes.iter().map(|s| (s.id.clone(), s)).collect();
    if !scene_map.contains_key(&bp.start_scene_id) {
        bail!("Scène de départ '{}' introuvable.", bp.start_scene_id);
    }

    let qmap = quest_bit_map(&bp.quests);

    // 1. Découverte BFS des états (scene_id, mask) atteignables
    let mut states: Vec<(String, u8)> = Vec::new();
    let mut visited: BTreeSet<(String, u8)> = BTreeSet::new();
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();

    let start_state = (bp.start_scene_id.clone(), 0u8);
    visited.insert(start_state.clone());
    queue.push_back(start_state);

    while let Some((sid, mask)) = queue.pop_front() {
        let Some(scene) = scene_map.get(&sid) else {
            continue;
        };
        states.push((sid.clone(), mask));

        let mut next_mask = mask;
        if let Some(qid) = scene.unlocks_quest.as_deref() {
            if let Some(&bit) = qmap.get(qid) {
                next_mask |= bit;
            }
        }

        if scene.is_ending {
            continue;
        }

        for idx in active_choice_indices(scene, next_mask, &qmap) {
            let next_state = (scene.choices[idx].target_scene_id.clone(), next_mask);
            if visited.insert(next_state.clone()) {
                queue.push_back(next_state);
            }
        }
    }

    // 2. Pré-allocation des identifiants par état
    let mut play_action_ids: BTreeMap<(String, u8), String> = BTreeMap::new();
    let mut play_stage_uuids: BTreeMap<(String, u8), String> = BTreeMap::new();
    for st in &states {
        play_action_ids.insert(st.clone(), Uuid::new_v4().to_string());
        play_stage_uuids.insert(st.clone(), Uuid::new_v4().to_string());
    }

    let cover_uuid = Uuid::new_v4().to_string();
    let cover_return_action_id = Uuid::new_v4().to_string();
    let start_play_action_id = play_action_ids
        .get(&(bp.start_scene_id.clone(), 0u8))
        .cloned()
        .unwrap();

    let mut stage_nodes: Vec<StageNode> = Vec::new();
    let mut action_nodes: Vec<ActionNode> = Vec::new();

    // Couverture en position 0
    stage_nodes.push(StageNode {
        uuid: cover_uuid.clone(),
        node_type: "cover".to_string(),
        name: bp.title.clone(),
        position: Position { x: 0, y: 0 },
        image: Some(assets.cover_image.clone()),
        audio: Some(assets.cover_tts.clone()),
        ok_transition: Some(Transition {
            action_node: start_play_action_id.clone(),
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
    });

    action_nodes.push(ActionNode {
        id: cover_return_action_id.clone(),
        name: "Retour couverture".to_string(),
        position: Position { x: 0, y: 0 },
        options: vec![cover_uuid.clone()],
    });

    // 3. Compilation de chaque état (scène, masque de quêtes)
    for (sid, mask) in &states {
        let scene = scene_map[sid];
        let play_action_id = play_action_ids[&(sid.clone(), *mask)].clone();
        let play_stage_uuid = play_stage_uuids[&(sid.clone(), *mask)].clone();

        let mut next_mask = *mask;
        if let Some(qid) = scene.unlocks_quest.as_deref() {
            if let Some(&bit) = qmap.get(qid) {
                next_mask |= bit;
            }
        }

        action_nodes.push(ActionNode {
            id: play_action_id,
            name: format!("Lire: {} [q{:b}]", scene.title, mask),
            position: Position { x: 0, y: 0 },
            options: vec![play_stage_uuid.clone()],
        });

        let scene_img = assets
            .scene_images
            .get(sid)
            .cloned()
            .unwrap_or_else(|| assets.cover_image.clone());
        let scene_audio = assets
            .scene_audios
            .get(sid)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Audio manquant pour la scène '{}'", sid))?;

        let active_indices = if scene.is_ending {
            Vec::new()
        } else {
            active_choice_indices(scene, next_mask, &qmap)
        };

        let ok_transition = if scene.is_ending || active_indices.is_empty() {
            // Écran de fin -> option Rejouer l'aventure
            let replay_stage_uuid = Uuid::new_v4().to_string();
            let replay_action_id = Uuid::new_v4().to_string();

            action_nodes.push(ActionNode {
                id: replay_action_id.clone(),
                name: format!("Fin: {}", scene.title),
                position: Position { x: 0, y: 0 },
                options: vec![replay_stage_uuid.clone()],
            });

            stage_nodes.push(StageNode {
                uuid: replay_stage_uuid,
                node_type: "stage".to_string(),
                name: "Rejouer l'aventure".to_string(),
                position: Position { x: 0, y: 0 },
                image: Some(assets.replay_image.clone()),
                audio: Some(assets.replay_tts.clone()),
                ok_transition: Some(Transition {
                    action_node: start_play_action_id.clone(),
                    option_index: 0,
                }),
                home_transition: Some(Transition {
                    action_node: cover_return_action_id.clone(),
                    option_index: 0,
                }),
                control_settings: ControlSettings {
                    wheel: true,
                    ok: true,
                    home: true,
                    pause: false,
                    autoplay: false,
                },
                square_one: false,
            });

            Transition {
                action_node: replay_action_id,
                option_index: 0,
            }
        } else {
            // Menu de choix (avec choix débloqués + choix verrouillés à indice)
            let menu_action_id = Uuid::new_v4().to_string();
            let mut menu_option_uuids: Vec<String> = Vec::new();
            let active_set: BTreeSet<usize> = active_indices.into_iter().collect();

            for (c_idx, choice) in scene.choices.iter().enumerate() {
                let is_unlocked = active_set.contains(&c_idx);
                if is_unlocked {
                    let target_key = (choice.target_scene_id.clone(), next_mask);
                    let target_action_id = play_action_ids
                        .get(&target_key)
                        .cloned()
                        .unwrap_or_else(|| start_play_action_id.clone());

                    let choice_stage_uuid = Uuid::new_v4().to_string();
                    menu_option_uuids.push(choice_stage_uuid.clone());

                    let c_img = assets
                        .choice_images
                        .get(&(sid.clone(), c_idx))
                        .cloned()
                        .unwrap_or_else(|| scene_img.clone());
                    let c_tts = assets
                        .choice_tts
                        .get(&(sid.clone(), c_idx))
                        .cloned()
                        .unwrap_or_else(|| assets.cover_tts.clone());

                    stage_nodes.push(StageNode {
                        uuid: choice_stage_uuid,
                        node_type: "stage".to_string(),
                        name: format!("Choix: {}", choice.label),
                        position: Position { x: 0, y: 0 },
                        image: Some(c_img),
                        audio: Some(c_tts),
                        ok_transition: Some(Transition {
                            action_node: target_action_id,
                            option_index: 0,
                        }),
                        home_transition: Some(Transition {
                            action_node: cover_return_action_id.clone(),
                            option_index: 0,
                        }),
                        control_settings: ControlSettings {
                            wheel: true,
                            ok: true,
                            home: true,
                            pause: false,
                            autoplay: false,
                        },
                        square_one: false,
                    });
                } else {
                    // Est-ce un choix verrouillé par une quête non encore acquise ?
                    let missing_required_quest = choice
                        .requires_quest
                        .as_deref()
                        .and_then(|qid| qmap.get(qid))
                        .map(|&bit| (next_mask & bit) == 0)
                        .unwrap_or(false);

                    let has_hint = choice
                        .locked_hint_text
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);

                    if missing_required_quest && has_hint {
                        let locked_stage_uuid = Uuid::new_v4().to_string();
                        let hint_stage_uuid = Uuid::new_v4().to_string();
                        let hint_action_id = Uuid::new_v4().to_string();
                        let return_idx = menu_option_uuids.len();

                        menu_option_uuids.push(locked_stage_uuid.clone());

                        let l_img = assets
                            .locked_choice_images
                            .get(&(sid.clone(), c_idx))
                            .cloned()
                            .unwrap_or_else(|| scene_img.clone());
                        let l_tts = assets
                            .locked_choice_tts
                            .get(&(sid.clone(), c_idx))
                            .cloned()
                            .unwrap_or_else(|| assets.cover_tts.clone());
                        let h_audio = assets
                            .locked_hint_audios
                            .get(&(sid.clone(), c_idx))
                            .cloned()
                            .unwrap_or_else(|| l_tts.clone());

                        action_nodes.push(ActionNode {
                            id: hint_action_id.clone(),
                            name: format!("Indice verrouillé: {}", choice.label),
                            position: Position { x: 0, y: 0 },
                            options: vec![hint_stage_uuid.clone()],
                        });

                        stage_nodes.push(StageNode {
                            uuid: locked_stage_uuid,
                            node_type: "stage".to_string(),
                            name: format!("Verrouillé: {}", choice.label),
                            position: Position { x: 0, y: 0 },
                            image: Some(l_img.clone()),
                            audio: Some(l_tts),
                            ok_transition: Some(Transition {
                                action_node: hint_action_id,
                                option_index: 0,
                            }),
                            home_transition: Some(Transition {
                                action_node: cover_return_action_id.clone(),
                                option_index: 0,
                            }),
                            control_settings: ControlSettings {
                                wheel: true,
                                ok: true,
                                home: true,
                                pause: false,
                                autoplay: false,
                            },
                            square_one: false,
                        });

                        stage_nodes.push(StageNode {
                            uuid: hint_stage_uuid,
                            node_type: "stage".to_string(),
                            name: format!("Message verrouillé: {}", choice.label),
                            position: Position { x: 0, y: 0 },
                            image: Some(l_img),
                            audio: Some(h_audio),
                            ok_transition: Some(Transition {
                                action_node: menu_action_id.clone(),
                                option_index: return_idx,
                            }),
                            home_transition: Some(Transition {
                                action_node: menu_action_id.clone(),
                                option_index: return_idx,
                            }),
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

            action_nodes.push(ActionNode {
                id: menu_action_id.clone(),
                name: format!("Choix: {} [q{:b}]", scene.title, next_mask),
                position: Position { x: 0, y: 0 },
                options: menu_option_uuids,
            });

            Transition {
                action_node: menu_action_id,
                option_index: 0,
            }
        };

        stage_nodes.push(StageNode {
            uuid: play_stage_uuid,
            node_type: "stage".to_string(),
            name: format!("Scène: {} [q{:b}]", scene.title, mask),
            position: Position { x: 0, y: 0 },
            image: Some(scene_img),
            audio: Some(scene_audio),
            ok_transition: Some(ok_transition),
            home_transition: Some(Transition {
                action_node: cover_return_action_id.clone(),
                option_index: 0,
            }),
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

    // 4. Vérification finale de l'intégrité des références
    let stage_ids: BTreeSet<&str> = stage_nodes.iter().map(|s| s.uuid.as_str()).collect();
    let action_map: BTreeMap<&str, &ActionNode> =
        action_nodes.iter().map(|a| (a.id.as_str(), a)).collect();

    for a in &action_nodes {
        if a.options.is_empty() {
            bail!("ActionNode '{}' sans aucune option.", a.name);
        }
        for opt in &a.options {
            if !stage_ids.contains(opt.as_str()) {
                bail!("ActionNode '{}' pointe vers un StageNode inexistant '{}'.", a.name, opt);
            }
        }
    }

    for s in &stage_nodes {
        for tr in [&s.ok_transition, &s.home_transition].into_iter().flatten() {
            let Some(target_action) = action_map.get(tr.action_node.as_str()) else {
                bail!(
                    "StageNode '{}' pointe vers un ActionNode inexistant '{}'.",
                    s.name,
                    tr.action_node
                );
            };
            if tr.option_index >= target_action.options.len() {
                bail!(
                    "StageNode '{}' a un option_index {} hors bornes sur '{}'.",
                    s.name,
                    tr.option_index,
                    target_action.name
                );
            }
        }
    }

    Ok(StoryPack {
        format: "v1".to_string(),
        title: bp.title.clone(),
        version: 1,
        description: bp.synopsis.clone(),
        stage_nodes,
        action_nodes,
    })
}

// ============================================================================
// Simulateur interactif intégré
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct StorySimulator {
    pub current_scene_id: String,
    pub quest_mask: u8,
    pub history: Vec<String>,
    pub last_banner: Option<String>,
}

impl StorySimulator {
    pub fn start(&mut self, bp: &StoryBlueprint) {
        self.current_scene_id = bp.start_scene_id.clone();
        self.quest_mask = 0;
        self.history.clear();
        self.last_banner = None;
        self.apply_scene_unlock(bp);
        if let Some(scene) = self.current_scene(bp) {
            self.history.push(scene.title.clone());
        }
    }

    fn apply_scene_unlock(&mut self, bp: &StoryBlueprint) {
        let qmap = quest_bit_map(&bp.quests);
        if let Some(scene) = self.current_scene(bp) {
            if let Some(qid) = scene.unlocks_quest.as_deref() {
                if let Some(&bit) = qmap.get(qid) {
                    if (self.quest_mask & bit) == 0 {
                        self.quest_mask |= bit;
                        let qname = bp
                            .quests
                            .iter()
                            .find(|q| q.id == qid)
                            .map(|q| q.name.as_str())
                            .unwrap_or(qid);
                        let msg = scene
                            .unlock_announcement
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("Quête débloquée : {}", qname));
                        self.last_banner = Some(format!("✨ {}", msg));
                    }
                }
            }
        }
    }

    pub fn current_scene<'a>(&self, bp: &'a StoryBlueprint) -> Option<&'a StoryScene> {
        bp.scenes.iter().find(|s| s.id == self.current_scene_id)
    }

    pub fn is_quest_unlocked(&self, bp: &StoryBlueprint, quest_id: &str) -> bool {
        let qmap = quest_bit_map(&bp.quests);
        qmap.get(quest_id)
            .map(|&bit| (self.quest_mask & bit) != 0)
            .unwrap_or(false)
    }

    pub fn visible_choices<'a>(&self, bp: &'a StoryBlueprint) -> Vec<(usize, &'a StoryChoice, bool)> {
        let Some(scene) = self.current_scene(bp) else {
            return Vec::new();
        };
        if scene.is_ending {
            return Vec::new();
        }
        let qmap = quest_bit_map(&bp.quests);
        let active_set: BTreeSet<usize> =
            active_choice_indices(scene, self.quest_mask, &qmap).into_iter().collect();

        let mut out = Vec::new();
        for (idx, ch) in scene.choices.iter().enumerate() {
            if active_set.contains(&idx) {
                out.push((idx, ch, true));
            } else {
                let missing_req = ch
                    .requires_quest
                    .as_deref()
                    .and_then(|qid| qmap.get(qid))
                    .map(|&bit| (self.quest_mask & bit) == 0)
                    .unwrap_or(false);
                let has_hint = ch
                    .locked_hint_text
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if missing_req && has_hint {
                    out.push((idx, ch, false));
                }
            }
        }
        out
    }

    pub fn select_choice(&mut self, bp: &StoryBlueprint, choice_idx: usize) {
        let Some(scene) = self.current_scene(bp) else {
            return;
        };
        let Some(choice) = scene.choices.get(choice_idx) else {
            return;
        };

        let qmap = quest_bit_map(&bp.quests);
        let req_ok = choice
            .requires_quest
            .as_deref()
            .and_then(|qid| qmap.get(qid))
            .map(|&bit| (self.quest_mask & bit) != 0)
            .unwrap_or(true);

        if !req_ok {
            let hint = choice
                .locked_hint_text
                .as_deref()
                .unwrap_or("Il te manque encore quelque chose pour emprunter ce chemin.");
            self.last_banner = Some(format!("🔒 {}", hint));
            return;
        }

        self.current_scene_id = choice.target_scene_id.clone();
        self.last_banner = None;
        self.apply_scene_unlock(bp);
        if let Some(next_scene) = self.current_scene(bp) {
            self.history.push(next_scene.title.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_blueprint() -> StoryBlueprint {
        StoryBlueprint {
            title: "Le Secret du Phare".to_string(),
            synopsis: "Une aventure à choix avec deux quêtes à débloquer.".to_string(),
            visual_style: "warm children watercolor storybook".to_string(),
            cover_prompt: "a magical lighthouse on a cliff".to_string(),
            characters: vec![
                StoryCharacter {
                    id: "narrator".into(),
                    name: "Narrateur".into(),
                    role: "Conteur".into(),
                    voice_profile: "narrator".into(),
                },
                StoryCharacter {
                    id: "lina".into(),
                    name: "Lina".into(),
                    role: "Héroïne".into(),
                    voice_profile: "child".into(),
                },
            ],
            quests: vec![
                StoryQuest {
                    id: "cle_cuivre".into(),
                    name: "Clé en cuivre".into(),
                    description: "Ouvre la porte du phare.".into(),
                },
                StoryQuest {
                    id: "lanterne".into(),
                    name: "Lanterne stellaire".into(),
                    description: "Éclaire le sommet.".into(),
                },
            ],
            start_scene_id: "hub".into(),
            scenes: vec![
                StoryScene {
                    id: "hub".into(),
                    title: "La crique".into(),
                    image_prompt: "sunny cove with lighthouse".into(),
                    is_ending: false,
                    unlocks_quest: None,
                    unlock_announcement: None,
                    dialogues: vec![DialogueLine {
                        speaker_id: "narrator".into(),
                        text: "Tu es devant le vieux phare.".into(),
                    }],
                    choices: vec![
                        StoryChoice {
                            label: "Fouiller les rochers".into(),
                            image_prompt: None,
                            target_scene_id: "rocks".into(),
                            requires_quest: None,
                            forbids_quest: Some("cle_cuivre".into()),
                            locked_hint_text: None,
                        },
                        StoryChoice {
                            label: "Ouvrir la porte du phare".into(),
                            image_prompt: None,
                            target_scene_id: "tower".into(),
                            requires_quest: Some("cle_cuivre".into()),
                            forbids_quest: None,
                            locked_hint_text: Some("La porte est fermée à clé !".into()),
                        },
                    ],
                },
                StoryScene {
                    id: "rocks".into(),
                    title: "Les rochers".into(),
                    image_prompt: "sea rocks with shining copper key".into(),
                    is_ending: false,
                    unlocks_quest: Some("cle_cuivre".into()),
                    unlock_announcement: Some("Bravo, tu as trouvé la clé en cuivre !".into()),
                    dialogues: vec![DialogueLine {
                        speaker_id: "lina".into(),
                        text: "Oh, une clé brille ici !".into(),
                    }],
                    choices: vec![StoryChoice {
                        label: "Retourner à la crique".into(),
                        image_prompt: None,
                        target_scene_id: "hub".into(),
                        requires_quest: None,
                        forbids_quest: None,
                        locked_hint_text: None,
                    }],
                },
                StoryScene {
                    id: "tower".into(),
                    title: "Le sommet".into(),
                    image_prompt: "glowing star lantern inside lighthouse".into(),
                    is_ending: true,
                    unlocks_quest: Some("lanterne".into()),
                    unlock_announcement: Some("Tu as allumé la lanterne stellaire !".into()),
                    dialogues: vec![DialogueLine {
                        speaker_id: "narrator".into(),
                        text: "Le phare illumine l'océan. Bravo !".into(),
                    }],
                    choices: vec![],
                },
            ],
        }
    }

    #[test]
    fn validates_compiles_and_deduplicates_assets() {
        let mut bp = sample_blueprint();
        let report = validate_and_repair_blueprint(&mut bp);
        assert!(report.errors.is_empty());
        assert_eq!(report.reachable_scenes, 3);
        assert_eq!(report.endings_count, 1);
        assert_eq!(report.unlockable_quests.len(), 2);
        assert!(report.compiled_states >= 4);

        let mut scene_images = BTreeMap::new();
        let mut scene_audios = BTreeMap::new();
        let mut choice_images = BTreeMap::new();
        let mut choice_tts = BTreeMap::new();
        let mut locked_choice_images = BTreeMap::new();
        let mut locked_choice_tts = BTreeMap::new();
        let mut locked_hint_audios = BTreeMap::new();

        for s in &bp.scenes {
            scene_images.insert(s.id.clone(), format!("img_{}.png", s.id));
            scene_audios.insert(s.id.clone(), format!("aud_{}.mp3", s.id));
            for i in 0..s.choices.len() {
                choice_images.insert((s.id.clone(), i), format!("cimg_{}_{}.png", s.id, i));
                choice_tts.insert((s.id.clone(), i), format!("ctts_{}_{}.mp3", s.id, i));
                locked_choice_images.insert((s.id.clone(), i), format!("limg_{}_{}.png", s.id, i));
                locked_choice_tts.insert((s.id.clone(), i), format!("ltts_{}_{}.mp3", s.id, i));
                locked_hint_audios.insert((s.id.clone(), i), format!("lh_{}_{}.mp3", s.id, i));
            }
        }

        let assets = CompiledStoryAssets {
            cover_image: "cover.png".into(),
            cover_tts: "cover.mp3".into(),
            replay_image: "replay.png".into(),
            replay_tts: "replay.mp3".into(),
            scene_images,
            scene_audios,
            choice_images,
            choice_tts,
            locked_choice_images,
            locked_choice_tts,
            locked_hint_audios,
        };

        let pack = compile_blueprint_to_studio_pack(&bp, &assets).unwrap();
        assert_eq!(pack.stage_nodes[0].node_type, "cover");
        assert!(pack.stage_nodes[0].square_one);

        // Vérifie que l'audio de 'hub' est bien réutilisé dans les deux états (q0 et q1)
        let hub_stages: Vec<_> = pack
            .stage_nodes
            .iter()
            .filter(|n| n.name.starts_with("Scène: La crique"))
            .collect();
        assert_eq!(hub_stages.len(), 2);
        assert_eq!(hub_stages[0].audio, Some("aud_hub.mp3".to_string()));
        assert_eq!(hub_stages[1].audio, Some("aud_hub.mp3".to_string()));
        assert_ne!(
            hub_stages[0].ok_transition.as_ref().unwrap().action_node,
            hub_stages[1].ok_transition.as_ref().unwrap().action_node
        );
    }

    #[test]
    fn simulator_handles_locked_then_unlocked_quest() {
        let mut bp = sample_blueprint();
        let _ = validate_and_repair_blueprint(&mut bp);

        let mut sim = StorySimulator::default();
        sim.start(&bp);
        assert_eq!(sim.current_scene_id, "hub");
        assert!(!sim.is_quest_unlocked(&bp, "cle_cuivre"));

        let choices = sim.visible_choices(&bp);
        assert_eq!(choices.len(), 2);
        assert!(choices[0].2);
        assert!(!choices[1].2);

        // Essai de la porte verrouillée
        sim.select_choice(&bp, 1);
        assert_eq!(sim.current_scene_id, "hub");
        assert!(sim.last_banner.as_deref().unwrap_or("").contains("fermée"));

        // Récupérer la clé puis revenir
        sim.select_choice(&bp, 0);
        assert_eq!(sim.current_scene_id, "rocks");
        assert!(sim.is_quest_unlocked(&bp, "cle_cuivre"));

        sim.select_choice(&bp, 0);
        assert_eq!(sim.current_scene_id, "hub");
        let choices_after = sim.visible_choices(&bp);
        assert_eq!(choices_after.len(), 1);
        assert!(choices_after[0].2);
        assert_eq!(choices_after[0].1.target_scene_id, "tower");

        let tower_choice_idx = choices_after[0].0;
        sim.select_choice(&bp, tower_choice_idx);
        assert_eq!(sim.current_scene_id, "tower");
        assert!(sim.is_quest_unlocked(&bp, "lanterne"));
        assert!(sim.current_scene(&bp).unwrap().is_ending);
    }
}

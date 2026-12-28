# 🔥 Lunii & FLAM Studio

Application de bureau Windows tout-en-un (écrite en **Rust** avec `eframe`/`egui`) pour créer, organiser et transférer des packs d'histoires audio sur **FLAM (moteur natif couleur `.plain.pk`)** et **Lunii v1/v2/v3 (STUdio `.zip`)**.

---

## ✨ Fonctionnalités principales

- **Moteur natif FLAM couleur (`.plain.pk`)** — validé sur matériel réel :
  - Écrans couleur `320×212` et vignette bibliothèque `≤104×104` au format natif `.lif`
  - Lecture MP3 stéréo `44,1 kHz` avec index binaire `.mp3map` (`audio.load(0, mp3, map)`)
  - Lecteur Lua 5.4 / LVGL à 2 niveaux (**Saisons / Thèmes → Épisodes**), badge **`[Lu]`** persistant, focus automatique sur le prochain épisode non écouté, reprise exacte (`progression.save`) et menu latéral (`±15 s`, navigation)
  - **Mises à jour incrémentales FLAM** : UUID stable (`.flam_pack_uuid`, avec récupération automatique depuis un `.plain.pk` existant), identifiants stables par hash pour les pistes/images et les badges `[Lu]`, et **transfert USB différentiel** (seuls les nouveaux épisodes et `main.lsf` sont copiés, progression `[Lu]` conservée)
- **Moteur Lunii Classique / STUdio (`.zip`)** : compatibilité complète conservée pour Ma Fabrique à Histoires v1/v2/v3 *(généré selon la spec STUdio standard ; retours communautaires bienvenus sur matériel Lunii v1/v2/v3)*
- **Catalogue Podcasts Jeunesse RSS (16 flux vérifiés)** + recherche **Apple Podcasts FR** + URL RSS libre :
  - Conversion transparente `M4A/AAC → MP3` via FFmpeg
  - **Dédoublonnage intelligent** des rediffusions et réétiquetages éditoriaux (`COLLECTION ... -`, `SPECIAL ... -`, `INEDIT -`) + filtre des bandes-annonces
  - **Regroupement automatique par séries/saisons** (`1/10`, `Épisode N`, `Partie N`) trié `01 → N`
  - **Classement automatique hybride par thèmes** (ex. *Mythologie & Dieux*, *Princesses & Fées*, *Contes Classiques & du Monde*, *Légende d'Arthur*, *Aventures & Grands Romans*, *Noël & Halloween*) via **Gemini Texte** (`gemini-3.5-flash-lite`) avec repli hors-ligne instantané
- **Histoires Interactives IA (Gemini)** : scénario complet multi-voix (TTS gratuit `edge-tts`), quêtes/objets à débloquer, choix verrouillés avec indice audio bienveillant, simulateur intégré et export natif FLAM ou STUdio
- **Synchronisation USB temps réel** (propulsée par `o-daneel/Lunii.QT`) :
  - Barre de progression USB en direct (`X / Y` fichiers)
  - Jauge d'espace libre dans la barre latérale permanente
  - Vrais noms des packs (`story_titles.json` + `thirdparty.db`) et **édition inline** directement dans la liste des histoires installées
- **Découpe Pub / Jingle & Normalisation FFmpeg** : presets 1-clic (*Sans découpe / France Inter* et *Chérie FM +65s*), mode MP3 étalon et boost audio
- **Interface moderne avec 2 thèmes** : *Studio Sombre Pro* (`🌙`) et *Atelier Chaleureux Clair* (`☀`), aperçu écran FLAM `320×212` en direct et journal pliable

---

## 📋 Prérequis

| Outil | Statut | Rôle |
| :--- | :--- | :--- |
| **Windows 10 / 11 (64-bit)** | Requis | Plateforme cible principale |
| **Rust 1.75+** (MSVC) | Requis pour compiler | Compilation de l'application (`rustup.rs`) |
| **FFmpeg** | Installable en 1 clic dans l'app | Conversion M4A→MP3, audio stéréo FLAM, découpe & boost |
| **Python 3.10+** | Installable en 1 clic dans l'app | Exécute `Lunii.QT` et la synthèse vocale gratuite (`edge-tts`) |
| **Clé API Gemini** | Optionnel | [Google AI Studio](https://aistudio.google.com/apikey) — histoires interactives IA & classement thématique rapide |

---

## 🚀 Installation & Compilation

```bash
git clone https://github.com/coolboy3325/lunii-flam-studio.git
cd lunii-flam-studio
cargo test
cargo build --release
```

L'exécutable est généré dans `target/release/lunii-pack-builder.exe`.

> ⚠️ **Important — Utiliser un dossier dédié vierge**  
> **Ne lancez pas** l'exécutable depuis le **Bureau**, `Téléchargements` ou un dossier contenant déjà vos fichiers : l'application est **portable** et crée automatiquement ses outils, réglages et packs à côté du `.exe` (`ffmpeg.exe`, `lunii_qt_engine/`, `Podcasts/`, `gemini_config.json`, `story_titles.json`, fichiers `.plain.pk` / `.zip`).  
> Copiez ou décompressez toujours l'exécutable dans un **dossier neuf et dédié** (par exemple `C:\LuniiStudio\`), puis créez un simple raccourci sur le Bureau si vous le souhaitez.

Au premier lancement :
1. Si **Python 3**, **FFmpeg** ou **Lunii.QT** manque, un **bandeau discret** apparaît en haut de la fenêtre avec le bouton **Tout installer en 1 clic** (télécharge et configure automatiquement chaque composant manquant, y compris `ffmpeg.exe` à côté de l'exécutable sans modifier le `PATH` Windows). Vous pouvez aussi les gérer individuellement dans **Paramètres → Dépendances système**.
2. Les voix neuronales gratuites (`edge-tts`) s'installent automatiquement au premier besoin.
3. *(Optionnel)* Ouvrez **Paramètres** pour renseigner votre clé API Gemini et choisir votre thème (`Studio Sombre` / `Atelier Clair`).

---

## 🧭 Guide rapide des 5 vues

1. **Podcasts RSS** : choisissez un des 16 podcasts prédéfinis, cherchez sur Apple Podcasts FR ou collez une URL RSS, puis cliquez sur **Télécharger & Ouvrir dans Atelier Packs**.
2. **Atelier Packs** : choisissez le format cible (**FLAM Couleur `.plain.pk`** ou **Lunii STUdio `.zip`**), vérifiez l'aperçu écran `320×212`, ajustez la découpe/voix/thèmes si besoin, puis cliquez sur **Générer & Envoyer sur FLAM / Lunii**.
3. **Histoire IA** : décrivez une idée, choisissez le nombre de quêtes et testez le livre-jeu dans le simulateur intégré avant l'export.
4. **Ma FLAM USB** : détectez votre conteuse, suivez l'espace libre et le transfert USB en direct, renommez vos packs custom, exportez ou supprimez en 1 clic.
5. **Paramètres** : clé Gemini, modèles, thème Clair/Sombre, dossier de téléchargement, thèmes par défaut et diagnostic des dépendances (`FFmpeg`, `Lunii.QT`).

---

## 🏗️ Architecture du projet

```text
src/
├── main.rs          # Interface egui (5 vues), trieur MP3, découpe audio, pont Lunii.QT
├── ui_theme.rs      # Design system (Studio Sombre Pro + Atelier Chaleureux Clair)
├── flam_native.rs   # Générateur .plain.pk natif FLAM (Lua 5.4/LVGL + .mp3map + .lif)
├── lif.rs           # Encodeur/décodeur d'images couleur .lif FLAM
├── podcast_rss.rs   # 16 presets RSS, recherche iTunes FR, dédoublonnage, tri saisons/thèmes
├── gemini.rs        # API Gemini Interactions (scénarios, images, classement thématique)
└── story_engine.rs  # Validation, simulateur et compilation STUdio (.zip)
```

---

## 🙏 Crédits & Avertissement légal

Ce projet communautaire s'appuie sur le travail open-source remarquable de :
- [o-daneel/Lunii.QT](https://github.com/o-daneel/Lunii.QT) (transfert USB & chiffrement des packs)
- [o-daneel/Flam.RE](https://github.com/o-daneel/Flam.RE) & [o-daneel/lif](https://github.com/o-daneel/lif) (documentation communautaire FLAM & format `.lif`)
- [jersou/studio-pack-generator](https://github.com/jersou/studio-pack-generator) (inspiration automatisation dossiers/podcasts)
- [emilk/egui](https://github.com/emilk/egui) & [edge-tts](https://github.com/rany2/edge-tts)

> **Important** : ce projet n'est pas affilié à Lunii. Il ne contient aucune clé propriétaire, aucun contenu protégé et ne contourne aucun DRM. Utilisez uniquement vos propres fichiers audio, des créations IA ou des flux RSS publics accessibles librement.

---

## 🇬🇧 English Summary

**Lunii & FLAM Studio** is a Windows desktop Rust app (`eframe`/`egui`) to build, organize, and USB-sync story packs for both **FLAM** (native color `.plain.pk`: `320×212` `.lif` images, stereo MP3 + `.mp3map`, Lua 5.4 / LVGL player with persistent `[Lu]` tracking and **incremental USB updates** using stable pack UUIDs & hashed episode IDs) and **classic Lunii v1/v2/v3** (STUdio `.zip` — hardware feedback welcome). Includes 16 curated French kids' RSS feeds with smart deduplication/season grouping, optional Gemini AI interactive branching stories & theme classification, real-time USB transfer progress via `Lunii.QT`, inline pack renaming, and Dark/Light themes.

Build with `cargo build --release` (Rust 1.75+, FFmpeg, Python 3.10+). Licensed under MIT.

> **Portable setup tip**: Always extract and run the executable inside its own **empty dedicated folder** (e.g. `C:\LuniiStudio\`), never directly from your Desktop or Downloads, since it stores `ffmpeg.exe`, `lunii_qt_engine/`, `Podcasts/`, config files, and generated packs alongside the `.exe`.

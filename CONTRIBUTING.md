# Contribuer à Lunii & FLAM Studio

Merci pour votre intérêt pour ce projet communautaire ! Voici comment contribuer proprement.

## Lancer les tests en local

```bash
cargo test
cargo build --release
```

Assurez-vous que `cargo test` passe sans erreur ni nouvel avertissement avant d'ouvrir une Pull Request.

## Ajouter un podcast jeunesse RSS

1. Vérifiez que le flux est **public, en HTTPS et librement accessible** (aucun contour de paywall ou authentification).
2. Testez que les épisodes audio répondent bien en `HTTP 200` (`audio/mpeg` ou `audio/mp4`).
3. Ajoutez une entrée dans `PRESET_KIDS_PODCASTS` dans `src/podcast_rss.rs`.
4. Mettez à jour l'assertion du nombre de presets dans `preset_list_has_valid_https_urls`.

## Bonnes pratiques

- Ne commitez **jamais** de clé API (`gemini_config.json`), de fichiers audio, de packs `.pk`/`.zip`, ni de données personnelles.
- Gardez les messages d'interface et commentaires clairs en français (et la documentation bilingue si possible).
- N'ajoutez aucun code lié au déchiffrement de contenus commerciaux officiels ou au contournement de DRM.

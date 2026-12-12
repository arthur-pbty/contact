# Contact

[contact.arthurp.fr](https://contact.arthurp.fr) : la page pour écrire à Arthur Puechberty, pour un projet ou un partenariat.

## Fonctionnalités

- Formulaire de contact (nom, e-mail, message) envoyé en `POST /envoyer`, sans JavaScript obligatoire.
- Messages enregistrés dans un fichier du dossier de données et, si un webhook est configuré, notifiés dans un salon Discord.
- Protection contre les abus : vérification de l'origine, champ piège, longueurs limitées, nombre d'envois limité par adresse IP (gardée en mémoire seulement).
- Pages de confirmation (`/merci`, `/oups`), Mentions légales, Confidentialité, pages d'erreur 403, 404, 405, 500 et 503.
- Aucun cookie, aucun outil de statistiques, aucune ressource tierce.

## Langues

Le français est à la racine, l'anglais sous `/en/` (`/en/`, `/en/thanks`, `/en/oops`, `/en/legal-notice`, `/en/privacy`). Le formulaire anglais renvoie vers les pages de confirmation anglaises. Chaque page indique ses deux versions (`hreflang` fr, en et x-default), envoie l'en-tête `Content-Language` et propose un bouton FR/EN. Un bandeau suggère l'autre langue selon la langue du navigateur, sans redirection automatique ; sa fermeture est gardée dans le stockage local (`lang-hint-dismissed`). Les pages anglaises pointent vers la version anglaise des autres sites.

## Organisation

- `site/` : les sources éditables (HTML, CSS, JavaScript, photos, logos). `site/en/` contient la version anglaise, `site/errors/` les pages d'erreur (et `site/errors/en/` leur traduction).
- `site-settings.json` : adresse publique et textes de l'image de partage (français et anglais).
- `scripts/build_site.py` : génère `dist/` (pages minifiées, assets versionnés par empreinte, image de partage 1200×630, sitemap bilingue, précompression gzip et Brotli). Il lance aussi deux contrôles : `check_mes_sites.py` (bloc « Mes sites » identique sur tous les sites) et `check_langues.py` (mêmes liens et mêmes sections dans les deux langues).
- `src/main.rs` : serveur Axum qui embarque `dist/` dans le binaire, choisit la variante compressée acceptée par le navigateur et ajoute les en-têtes de sécurité (CSP stricte, `nosniff`, `Referrer-Policy`…).
- `dist/` : généré, ignoré par git. Ne pas le modifier à la main.

## Configuration

Variables d'environnement (fichier `.env`, jamais versionné) :

| Variable | Rôle |
| --- | --- |
| `BIND_ADDR` | adresse d'écoute (défaut `127.0.0.1:8080`) |
| `DATA_DIR` | dossier où sont enregistrés les messages (défaut `./data`) |
| `ALLOWED_ORIGIN` | origine acceptée pour le formulaire (défaut `https://contact.arthurp.fr`) |
| `DISCORD_WEBHOOK_URL` | facultatif : webhook Discord qui reçoit chaque message |
| `MAINTENANCE_MODE` | `1` pour répondre 503 partout |

## Développer

```bash
python3 -m venv .venv && .venv/bin/pip install -r requirements-build.txt
.venv/bin/python scripts/build_site.py
BIND_ADDR=127.0.0.1:8080 cargo run   # http://127.0.0.1:8080
```

Le contenu est embarqué à la compilation : après une modification dans `site/`, relancer `build_site.py` puis le serveur.

## Tests

```bash
cargo test   # routes, redirections, en-têtes, pages d'erreur, langues
```

## Déployer

```bash
docker compose up -d --build   # image distroless, conteneur en lecture seule, port 8083
```

En production, le conteneur tourne dans le LXC Docker du homelab, derrière Caddy qui gère le HTTPS. `MAINTENANCE_MODE=1` fait répondre toutes les pages en 503 (page de maintenance dans les deux langues) ; `/healthz` reste disponible.

Le dossier `./data` est monté dans le conteneur pour garder les messages.

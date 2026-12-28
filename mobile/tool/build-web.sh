#!/usr/bin/env bash
# Construit l'app web et la pose là où le serveur la prend à la compilation (src/server/web/app).
#   bash mobile/tool/build-web.sh        puis   cargo build --bin homesmart-server
# Flutter doit être dans le PATH (ou FLUTTER=/chemin/bin/flutter).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
out=../src/server/web/app

# Git Bash (Windows) prendrait « /app/ » pour un chemin de fichier.
export MSYS2_ARG_CONV_EXCL='--base-href'
# --csp : aucun code fabriqué dans la page. Sans CDN : le moteur vient du serveur, pas de Google.
"${FLUTTER:-flutter}" build web --release --csp --no-web-resources-cdn --no-wasm-dry-run --base-href=/app/

find "$out" -mindepth 1 ! -name README.md -delete
cp -r build/web/. "$out/"
# Inutiles ici : le seul moteur demandé (web/flutter_bootstrap.js) est canvaskit.wasm ; le module de
# Flutter pour garder les fichiers est remplacé par sw.js.
find "$out" -name '*.symbols' -delete
rm -rf "$out"/canvaskit/*/
find "$out/canvaskit" -type f ! -name 'canvaskit.*' -delete
rm -f "$out/flutter_service_worker.js" "$out/flutter.js" "$out/flutter.js.map" "$out/.last_build_id"
echo "App web $(sed -n 's/.*"version":"\([^"]*\)".*/\1/p' "$out/version.json") : $(du -sh "$out" | cut -f1) dans src/server/web/app"

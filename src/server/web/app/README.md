L'app web compilée se pose ici : `bash mobile/tool/build-web.sh` (Flutter nécessaire). `build.rs` la
met dans `homesmart-server`, qui la sert à `/app/`. Sans elle, le serveur se compile et fonctionne
quand même : `/app/` dit alors qu'elle manque.

Rien d'autre que ce fichier n'est gardé par git.

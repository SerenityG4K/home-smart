#!/usr/bin/env bash
# Signe l'APK de la release et vérifie le résultat (.github/workflows/release.yml, travail android-sign).
#
#   sign-apk.sh A_SIGNER.apk SIGNÉ.apk
#
# KEYSTORE (fichier PKCS#12 en base64), KEY_PASSWORD : la clé ; VERSION : celle attendue dans l'APK.
# Sur un tag, la clé est obligatoire et doit être celle de signing-cert.sha256. Ailleurs, une clé
# jetable la remplace : l'APK obtenu sert à essayer, pas à être publié.
set -euo pipefail
in="$1" out="$2"
here="$(cd "$(dirname "$0")" && pwd)"
tools="$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)"
refuse() { echo "::error::$1"; exit 1; }

umask 077
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
ks="$work/cle.p12"
if [ "${GITHUB_REF_TYPE:-}" = tag ]; then
  if [ -z "${KEYSTORE:-}" ] || [ -z "${KEY_PASSWORD:-}" ]; then
    refuse "clé Android absente de l'environnement release : mobile/android/signing-key.ps1 -Send (docs/RELEASES.md)"
  fi
  printf '%s' "$KEYSTORE" | base64 -d > "$ks"
else
  echo "Pas de tag : signature d'essai, avec une clé jetable."
  KEY_PASSWORD="$(openssl rand -hex 24)"
  export KEY_PASSWORD
  keytool -genkeypair -keystore "$ks" -storetype PKCS12 -alias homesmart -keyalg RSA -keysize 2048 \
    -validity 2 -dname 'CN=Essai' -storepass:env KEY_PASSWORD
fi
unset KEYSTORE

"$tools/zipalign" -c 4 "$in" || refuse "APK mal aligné"
# Remplace la signature de mise au point posée par Gradle.
"$tools/apksigner" sign --ks "$ks" --ks-type PKCS12 --ks-key-alias homesmart --ks-pass env:KEY_PASSWORD \
  --out "$work/signe.apk" "$in"

"$tools/apksigner" verify --verbose --print-certs "$work/signe.apk" | tee "$work/verif.txt"
got="$(grep -oE 'certificate SHA-256 digest: [0-9a-f]{64}' "$work/verif.txt" | awk '{print $NF}' | sort -u)"
if [ "${GITHUB_REF_TYPE:-}" = tag ]; then
  want="$(tr -d '[:space:]' < "$here/signing-cert.sha256")"
else
  want="$(keytool -J-Duser.language=en -list -v -keystore "$ks" -storetype PKCS12 -alias homesmart \
    -storepass:env KEY_PASSWORD | sed -n 's/^[[:space:]]*SHA256: //p' | head -1 | tr -d ':[:space:]' | tr A-F a-f)"
fi
[ -n "$want" ] && [ "$got" = "$want" ] || refuse "l'APK est signé par « $got », pas par la clé attendue « $want »"

"$tools/aapt2" dump badging "$work/signe.apk" > "$work/fiche.txt"
head -1 "$work/fiche.txt"
grep -q "^package: name='io.github.serenityg4k.homesmart_mobile' .*versionName='$VERSION'" "$work/fiche.txt" \
  || refuse "l'APK n'est pas l'app HomeSmart $VERSION"
if grep -q '^application-debuggable' "$work/fiche.txt"; then refuse "APK de mise au point"; fi

mv "$work/signe.apk" "$out"
chmod 0644 "$out"
echo "$out : signé, certificat $got"

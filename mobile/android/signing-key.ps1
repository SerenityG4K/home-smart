<#
La clé qui signe l'app Android (docs/RELEASES.md).

Android n'accepte une mise à jour que si elle porte la même signature que l'app installée : cette clé
se crée une seule fois, ne va jamais dans le dépôt, et se sauvegarde.

  -Create        crée la clé, et son mot de passe tiré au hasard
  -CopyPassword  copie ce mot de passe dans le presse-papiers (à ranger dans un gestionnaire de mots de passe)
  -Send          envoie la clé dans les secrets GitHub de l'environnement « release » (tags v* seulement)

Le mot de passe n'est jamais affiché. Il est gardé chiffré par Windows, pour ce compte, sur ce PC :
sans copie ailleurs, il est perdu avec le PC, et la clé avec lui.
#>
param(
    [switch]$Create,
    [switch]$CopyPassword,
    [switch]$Send,
    [string]$Dir = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'HomeSmart-cle-Android'),
    [string]$CertFile = (Join-Path $PSScriptRoot 'signing-cert.sha256'),
    [string]$Repo = 'SerenityG4K/home-smart'
)
$ErrorActionPreference = 'Stop'
$key = Join-Path $Dir 'homesmart-android.p12'
$sealed = Join-Path $Dir 'mot-de-passe.dpapi'
$alias = 'homesmart'

function Find-Keytool {
    $places = @()
    if ($env:JAVA_HOME) { $places += Join-Path $env:JAVA_HOME 'bin\keytool.exe' }
    $places += "$env:ProgramFiles\Android\Android Studio\jbr\bin\keytool.exe"
    $places += Get-ChildItem "$env:ProgramFiles\Java\jdk*\bin\keytool.exe", "$env:ProgramFiles\Eclipse Adoptium\*\bin\keytool.exe" -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName }
    $found = $places | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $found) { throw 'keytool introuvable : installe un JDK (17 ou plus).' }
    $found
}

function Read-Password {
    if (-not (Test-Path $sealed)) { throw "pas de clé dans $Dir : lance d'abord -Create" }
    $secure = Get-Content $sealed -Raw | ForEach-Object { $_.Trim() } | ConvertTo-SecureString
    (New-Object System.Net.NetworkCredential('', $secure)).Password
}

# Empreinte du certificat : publique, elle sert à reconnaître la clé. Prouve aussi que le mot de passe
# rangé ouvre bien le fichier rangé.
function Get-Fingerprint {
    $env:HOMESMART_ANDROID_PASSWORD = Read-Password
    try {
        $text = & (Find-Keytool) '-J-Duser.language=en' -list -v -keystore $key -storetype PKCS12 -alias $alias '-storepass:env' HOMESMART_ANDROID_PASSWORD
        if ($LASTEXITCODE -ne 0) { throw "le mot de passe rangé n'ouvre pas $key" }
    } finally { Remove-Item Env:HOMESMART_ANDROID_PASSWORD }
    $line = $text | Where-Object { $_ -match '^\s*SHA256: ([0-9A-F:]{95})\s*$' } | Select-Object -First 1
    if (-not $line) { throw 'empreinte du certificat illisible' }
    ($line -replace '^\s*SHA256:\s*', '' -replace '[:\s]', '').ToLowerInvariant()
}

function Invoke-Gh([string[]]$Arguments, [string]$Text) {
    $Text | & gh @Arguments | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "gh $($Arguments[0]) $($Arguments[1]) a échoué" }
}

if ($Create) {
    if ((Test-Path $key) -or (Test-Path $sealed)) {
        throw "une clé existe déjà dans $Dir. Avec une autre, les téléphones refuseraient les prochaines versions."
    }
    $keytool = Find-Keytool
    New-Item -ItemType Directory -Force $Dir | Out-Null
    # Ce compte, Windows et les administrateurs : aucun droit hérité du dossier parent.
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    & icacls $Dir /inheritance:r /grant:r "*${me}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "droits du dossier $Dir non réglés" }
    $bytes = New-Object byte[] 24
    $random = [Security.Cryptography.RandomNumberGenerator]::Create()
    $random.GetBytes($bytes)
    $password = -join ($bytes | ForEach-Object { $_.ToString('x2') })
    # Rangé avant de créer la clé : jamais de clé sans son mot de passe.
    ConvertTo-SecureString $password -AsPlainText -Force | ConvertFrom-SecureString | Set-Content $sealed -Encoding Ascii
    $env:HOMESMART_ANDROID_PASSWORD = $password
    try {
        & $keytool -genkeypair -keystore $key -storetype PKCS12 -alias $alias -keyalg RSA -keysize 4096 -sigalg SHA256withRSA -validity 36500 -dname 'CN=HomeSmart' '-storepass:env' HOMESMART_ANDROID_PASSWORD
        if ($LASTEXITCODE -ne 0) { throw 'keytool a échoué' }
    } catch {
        Remove-Item $sealed
        throw
    } finally { Remove-Item Env:HOMESMART_ANDROID_PASSWORD }
    $print = Get-Fingerprint
    [IO.File]::WriteAllText($CertFile, "$print`n")
    Write-Output "Clé créée : $key"
    Write-Output "Empreinte de son certificat (publique) : $print"
    Write-Output "Écrite dans $CertFile"
}

if ($CopyPassword) {
    Set-Clipboard -Value (Read-Password)
    Write-Output 'Mot de passe copié : colle-le dans ton gestionnaire de mots de passe.'
}

if ($Send) {
    $known = (Get-Content $CertFile -Raw).Trim()
    if ((Get-Fingerprint) -ne $known) { throw "cette clé n'est pas celle du dépôt ($CertFile)" }
    $OutputEncoding = New-Object System.Text.ASCIIEncoding
    # Environnement réservé aux tags v* : aucune branche, aucun lancement à la main ne lit ces secrets.
    Invoke-Gh @('api', '-X', 'PUT', "repos/$Repo/environments/release", '--input', '-') '{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
    $rules = & gh api "repos/$Repo/environments/release/deployment-branch-policies" --jq '.branch_policies[].name'
    if ($rules -notcontains 'v*') {
        Invoke-Gh @('api', '-X', 'POST', "repos/$Repo/environments/release/deployment-branch-policies", '--input', '-') '{"name":"v*","type":"tag"}'
    }
    Invoke-Gh @('secret', 'set', 'HOMESMART_ANDROID_KEYSTORE', '--env', 'release', '--repo', $Repo) ([Convert]::ToBase64String([IO.File]::ReadAllBytes($key)))
    Invoke-Gh @('secret', 'set', 'HOMESMART_ANDROID_PASSWORD', '--env', 'release', '--repo', $Repo) (Read-Password)
    Write-Output "Clé envoyée dans les secrets GitHub de $Repo (environnement « release », tags v* seulement)."
}

if (-not ($Create -or $CopyPassword -or $Send)) { Get-Help $PSCommandPath }

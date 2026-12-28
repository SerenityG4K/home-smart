/// Profil de l'app : adresse du serveur, identifiant, empreintes retenues (préférences), et jeton
/// de session (stockage sécurisé : Keystore Android, Trousseau iOS). Dans un navigateur, la session
/// est un cookie que l'app ne lit pas. Le mot de passe n'est jamais gardé.
library;

import 'dart:convert';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

class Profile {
  Profile({this.server = '', this.user = '', this.remember = true, Map<String, String>? pins}) : pins = pins ?? {};

  String server;
  String user;
  bool remember;

  /// Empreinte du certificat acceptée pour chaque serveur (« hôte:port »).
  final Map<String, String> pins;

  Map<String, Object?> toJson() => {'server': server, 'user': user, 'remember': remember, 'pins': pins};

  factory Profile.fromJson(Map<String, Object?> j) => Profile(
        server: j['server'] is String ? j['server'] as String : '',
        user: j['user'] is String ? j['user'] as String : '',
        remember: j['remember'] is bool ? j['remember'] as bool : true,
        pins: {
          if (j['pins'] is Map)
            for (final e in (j['pins'] as Map).entries)
              if (e.key is String && e.value is String) e.key as String: e.value as String,
        },
      );
}

/// Où le profil et le jeton sont rangés.
abstract class ProfileStore {
  Future<Profile> load();
  Future<void> save(Profile p);
  Future<String?> loadToken();

  /// Vide : efface le jeton.
  Future<void> saveToken(String token);

  /// Alertes activées sur cet appareil, app fermée comprise (`null` : non).
  Future<AlertsWish?> loadAlerts();
  Future<void> saveAlerts(AlertsWish? wish);

  /// Session à fermer, demandé alors que le serveur ne répondait pas (`null` : aucune).
  Future<String?> loadUnfinishedLogout();
  Future<void> saveUnfinishedLogout(String? session);
}

/// Alertes voulues sur cet appareil : l'abonnement donné au serveur, et ce qu'il doit envoyer.
class AlertsWish {
  const AlertsWish(this.endpoint, this.level);
  final String endpoint;

  /// `critical` ou `warning`.
  final String level;

  static AlertsWish? parse(String? text) {
    try {
      final j = jsonDecode(text ?? '');
      return j is Map && j['endpoint'] is String && j['level'] is String ? AlertsWish(j['endpoint'] as String, j['level'] as String) : null;
    } on FormatException {
      return null;
    }
  }
}

/// Le profil, dans les préférences de l'app (ou de la page).
abstract class _PrefsStore implements ProfileStore {
  static const _profileKey = 'homesmart.profile';
  static const _tokenKey = 'homesmart.token';
  static const _alertsKey = 'homesmart.alerts';
  static const _logoutKey = 'homesmart.logout';

  @override
  Future<Profile> load() async {
    final prefs = await SharedPreferences.getInstance();
    final text = prefs.getString(_profileKey);
    if (text == null) {
      return Profile();
    }
    try {
      return Profile.fromJson((jsonDecode(text) as Map).cast<String, Object?>());
    } catch (_) {
      return Profile();
    }
  }

  @override
  Future<void> save(Profile p) async {
    final prefs = await SharedPreferences.getInstance();
    await prefs.setString(_profileKey, jsonEncode(p.toJson()));
  }

  @override
  Future<AlertsWish?> loadAlerts() async => AlertsWish.parse((await SharedPreferences.getInstance()).getString(_alertsKey));

  @override
  Future<void> saveAlerts(AlertsWish? wish) async {
    final prefs = await SharedPreferences.getInstance();
    if (wish == null) {
      await prefs.remove(_alertsKey);
    } else {
      await prefs.setString(_alertsKey, jsonEncode({'endpoint': wish.endpoint, 'level': wish.level}));
    }
  }

  @override
  Future<String?> loadUnfinishedLogout() async => (await SharedPreferences.getInstance()).getString(_logoutKey);

  @override
  Future<void> saveUnfinishedLogout(String? session) async {
    final prefs = await SharedPreferences.getInstance();
    session == null ? await prefs.remove(_logoutKey) : await prefs.setString(_logoutKey, session);
  }
}

/// Navigateur : la session tient dans le cookie ; ici, seulement si l'app en a ouvert une (pour la
/// reprendre sans montrer l'écran de connexion).
class PageProfileStore extends _PrefsStore {
  @override
  Future<String?> loadToken() async => (await SharedPreferences.getInstance()).getString(_PrefsStore._tokenKey);

  @override
  Future<void> saveToken(String token) async {
    final prefs = await SharedPreferences.getInstance();
    token.isEmpty ? await prefs.remove(_PrefsStore._tokenKey) : await prefs.setString(_PrefsStore._tokenKey, token);
  }
}

/// Téléphone.
class DeviceProfileStore extends _PrefsStore {
  static const _tokenKey = _PrefsStore._tokenKey;

  final FlutterSecureStorage _secure = const FlutterSecureStorage(
    // Jeton lisible seulement appareil déverrouillé, jamais restauré sur un autre iPhone.
    iOptions: IOSOptions(accessibility: KeychainAccessibility.unlocked_this_device),
  );

  @override
  Future<String?> loadToken() async {
    try {
      final t = await _secure.read(key: _tokenKey);
      return (t == null || t.isEmpty) ? null : t;
    } catch (_) {
      // Stockage illisible (restauration d'une sauvegarde, clé perdue) : nouvelle connexion.
      return null;
    }
  }

  @override
  Future<void> saveToken(String token) async {
    try {
      if (token.isEmpty) {
        await _secure.delete(key: _tokenKey);
      } else {
        await _secure.write(key: _tokenKey, value: token);
      }
    } catch (_) {
      // Pas de stockage sécurisé : la session ne survivra pas à la fermeture de l'app.
    }
  }
}

/// Rangement en mémoire (essais).
class MemoryProfileStore implements ProfileStore {
  MemoryProfileStore([Profile? p]) : _profile = p ?? Profile();
  Profile _profile;
  String? _token;
  AlertsWish? _alerts;

  @override
  Future<Profile> load() async => Profile.fromJson(_profile.toJson());

  @override
  Future<void> save(Profile p) async => _profile = Profile.fromJson(p.toJson());

  @override
  Future<String?> loadToken() async => _token;

  @override
  Future<void> saveToken(String token) async => _token = token.isEmpty ? null : token;

  @override
  Future<AlertsWish?> loadAlerts() async => _alerts;

  @override
  Future<void> saveAlerts(AlertsWish? wish) async => _alerts = wish;

  String? _logout;

  @override
  Future<String?> loadUnfinishedLogout() async => _logout;

  @override
  Future<void> saveUnfinishedLogout(String? session) async => _logout = session;
}

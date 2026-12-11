/// Profil de l'app : adresse du serveur, identifiant, empreintes retenues (préférences), et jeton
/// de session (stockage sécurisé : Keystore Android, Trousseau iOS). Le mot de passe n'est jamais
/// gardé.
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
}

/// Rangement réel de l'app.
class DeviceProfileStore implements ProfileStore {
  static const _profileKey = 'homesmart.profile';
  static const _tokenKey = 'homesmart.token';

  final FlutterSecureStorage _secure = const FlutterSecureStorage(
    // Jeton lisible seulement appareil déverrouillé, jamais restauré sur un autre iPhone.
    iOptions: IOSOptions(accessibility: KeychainAccessibility.unlocked_this_device),
  );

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

  @override
  Future<Profile> load() async => Profile.fromJson(_profile.toJson());

  @override
  Future<void> save(Profile p) async => _profile = Profile.fromJson(p.toJson());

  @override
  Future<String?> loadToken() async => _token;

  @override
  Future<void> saveToken(String token) async => _token = token.isEmpty ? null : token;
}

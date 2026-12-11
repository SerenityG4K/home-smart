/// Stockage « sécurisé » de la version Windows de mise au point : en mémoire seulement (le jeton
/// de session ne survit pas à la fermeture de l'app). Les vraies plateformes de l'app, Android et
/// iOS, utilisent le Keystore et le Trousseau.
library;

import 'package:flutter_secure_storage_platform_interface/flutter_secure_storage_platform_interface.dart';

class FlutterSecureStorageWindows extends FlutterSecureStoragePlatform {
  final Map<String, String> _values = {};

  static void registerWith() {
    FlutterSecureStoragePlatform.instance = FlutterSecureStorageWindows();
  }

  @override
  Future<void> write({required String key, required String value, required Map<String, String> options}) async => _values[key] = value;

  @override
  Future<String?> read({required String key, required Map<String, String> options}) async => _values[key];

  @override
  Future<bool> containsKey({required String key, required Map<String, String> options}) async => _values.containsKey(key);

  @override
  Future<void> delete({required String key, required Map<String, String> options}) async => _values.remove(key);

  @override
  Future<Map<String, String>> readAll({required Map<String, String> options}) async => Map.of(_values);

  @override
  Future<void> deleteAll({required Map<String, String> options}) async => _values.clear();
}

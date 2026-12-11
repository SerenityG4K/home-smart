/// Pilote de `integration_test/app_test.dart` : écrit les captures reçues en PNG dans
/// `HOMESMART_SHOTS` (par défaut `build/screenshots`).
library;

import 'dart:convert';
import 'dart:io';

import 'package:integration_test/integration_test_driver.dart';

Future<void> main() => integrationDriver(responseDataCallback: (data) async {
      final shots = (data?['screenshots'] as Map?) ?? const {};
      final dir = Directory(Platform.environment['HOMESMART_SHOTS'] ?? 'build/screenshots')..createSync(recursive: true);
      for (final e in shots.entries) {
        File('${dir.path}${Platform.pathSeparator}${e.key}.png').writeAsBytesSync(base64Decode(e.value as String));
      }
      stdout.writeln('${shots.length} capture(s) dans ${dir.path}');
    });

import 'dart:io';

import 'package:device_info_plus/device_info_plus.dart';
import 'package:material_ui/material_ui.dart';

import 'api/client.dart';
import 'api/profile.dart';
import 'ui/app.dart';

/// Nom présenté au serveur, noté au journal avec chaque action : « HomeSmart Mobile (modèle) ».
Future<String> clientName() async {
  String model = '';
  try {
    final info = DeviceInfoPlugin();
    if (Platform.isAndroid) {
      final a = await info.androidInfo;
      model = '${a.manufacturer} ${a.model}'.trim();
    } else if (Platform.isIOS) {
      final i = await info.iosInfo;
      model = i.modelName.isNotEmpty ? i.modelName : i.model;
    } else if (Platform.isWindows) {
      model = (await info.windowsInfo).computerName;
    }
  } catch (_) {
    // Modèle inconnu : le nom seul suffit.
  }
  final short = model.length > 40 ? model.substring(0, 40) : model;
  return short.isEmpty ? 'HomeSmart Mobile' : 'HomeSmart Mobile ($short)';
}

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final client = HomeSmartClient(store: DeviceProfileStore(), clientName: await clientName());
  await client.start();
  runApp(HomeSmartApp(client: client, initialServer: const String.fromEnvironment('HOMESMART_SERVER')));
}

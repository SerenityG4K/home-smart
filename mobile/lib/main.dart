import 'package:material_ui/material_ui.dart';

import 'api/client.dart';
import 'platform/platform.dart';
import 'ui/app.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final client = HomeSmartClient(store: deviceStore(), clientName: await deviceName());
  await client.start();
  runApp(HomeSmartApp(client: client, initialServer: const String.fromEnvironment('HOMESMART_SERVER')));
}

/// Éléments partagés : bandeaux, confirmations, formats français.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import 'theme.dart';

/// Nombre à la française : « 125,3 ».
String fr(num x, [int decimals = 1]) => x.toStringAsFixed(decimals).replaceAll('.', ',');

/// Puissance : « 45 W », « 1,4 kW ».
String watts(double w) => w >= 1000 ? '${fr(w / 1000, 1)} kW' : '${fr(w, w < 10 ? 1 : 0)} W';

/// Énergie : « 320 Wh », « 2,45 kWh ».
String energy(double wh) => wh >= 1000 ? '${fr(wh / 1000, 2)} kWh' : '${fr(wh, 0)} Wh';

/// Durée : « 45 s », « 12 min », « 2 h 05 ».
String duration(int secs) {
  if (secs < 60) {
    return '$secs s';
  }
  if (secs < 3600) {
    return '${secs ~/ 60} min';
  }
  return '${secs ~/ 3600} h ${((secs % 3600) ~/ 60).toString().padLeft(2, '0')}';
}

String two(int n) => n.toString().padLeft(2, '0');

/// Empreinte sur deux lignes, plus lisible à comparer.
String fingerprintLines(String fp) {
  final parts = fp.split(':');
  if (parts.length < 4) {
    return fp;
  }
  final half = parts.length ~/ 2;
  return '${parts.sublist(0, half).join(':')}\n${parts.sublist(half).join(':')}';
}

/// Bandeau en haut de l'écran.
class StatusBanner extends StatelessWidget {
  const StatusBanner({super.key, required this.color, required this.icon, required this.text});
  final Color color;
  final IconData icon;
  final String text;

  @override
  Widget build(BuildContext context) => Container(
        width: double.infinity,
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
        color: color.withValues(alpha: 0.16),
        child: Row(children: [
          Icon(icon, color: color, size: 20),
          const SizedBox(width: 10),
          Expanded(child: Text(text, style: TextStyle(color: color, fontSize: 13, fontWeight: FontWeight.w600))),
        ]),
      );
}

/// Bandeau rouge tant que admin/admin sert, et bandeau de reconnexion.
class SessionBanners extends StatelessWidget {
  const SessionBanners({super.key, required this.client});
  final HomeSmartClient client;

  @override
  Widget build(BuildContext context) {
    final s = client.state;
    return Column(mainAxisSize: MainAxisSize.min, children: [
      if (client.welcome?.defaultCredentials ?? false)
        const StatusBanner(
          key: Key('default-credentials'),
          color: Palette.crit,
          icon: Icons.warning_amber_rounded,
          text: 'Identifiants par défaut admin / admin encore en service : change-les (onglet Compte).',
        ),
      if (s.phase == LinkPhase.offline || (s.phase == LinkPhase.connecting && client.welcome != null))
        StatusBanner(
          color: Palette.warn,
          icon: Icons.cloud_off_rounded,
          text: s.reason == null || s.reason == 'en pause' ? 'Reconnexion au serveur…' : 'Reconnexion au serveur… (${s.reason})',
        ),
    ]);
  }
}

/// Demande de confirmation ; `true` si l'utilisateur accepte.
Future<bool> confirm(BuildContext context, {required String title, required String message, required String action, bool danger = false}) async {
  final ok = await showDialog<bool>(
    context: context,
    builder: (c) => AlertDialog(
      backgroundColor: Palette.surface,
      title: Text(title),
      content: Text(message),
      actions: [
        TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Annuler')),
        FilledButton(
          style: danger ? FilledButton.styleFrom(backgroundColor: Palette.crit, foregroundColor: Palette.bg) : null,
          onPressed: () => Navigator.pop(c, true),
          child: Text(action),
        ),
      ],
    ),
  );
  return ok ?? false;
}

void toast(BuildContext context, String text) {
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));
}

/// Texte d'attente au centre.
class Waiting extends StatelessWidget {
  const Waiting(this.text, {super.key});
  final String text;

  @override
  Widget build(BuildContext context) => Center(
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          const SizedBox(width: 28, height: 28, child: CircularProgressIndicator(strokeWidth: 2.5)),
          const SizedBox(height: 14),
          Text(text, style: const TextStyle(color: Palette.muted)),
        ]),
      );
}

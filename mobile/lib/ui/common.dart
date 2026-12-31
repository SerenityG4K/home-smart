/// Éléments partagés : bandeaux, confirmations, formats français.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import 'theme.dart';
import 'watch.dart';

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

/// Titre d'une page de l'écran principal ; il défile avec elle. `sentence` : ce qui compte en
/// premier, puis le reste, plus discret.
class PageTitle extends StatelessWidget {
  const PageTitle(this.text, {super.key, this.sentence});
  final String text;
  final (String, String)? sentence;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(20, 18, 20, 4),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Semantics(header: true, child: Text(text, style: const TextStyle(fontSize: 30, height: 1.15, fontWeight: FontWeight.w700))),
          if (sentence case (final strong, final rest)?)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: Text.rich(
                TextSpan(text: strong, style: const TextStyle(fontWeight: FontWeight.w600), children: [TextSpan(text: rest, style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w400))]),
                style: const TextStyle(fontSize: 15, height: 1.35),
              ),
            ),
        ]),
      );
}

/// Intertitre d'une page.
class SectionTitle extends StatelessWidget {
  const SectionTitle(this.text, {super.key});
  final String text;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(20, 22, 20, 10),
        child: Semantics(header: true, child: Text(text, style: const TextStyle(fontSize: 15, color: Palette.muted, fontWeight: FontWeight.w700))),
      );
}

/// Bandeau en haut de l'écran.
class StatusBanner extends StatelessWidget {
  const StatusBanner({super.key, required this.color, required this.icon, required this.text, this.onTap});
  final Color color;
  final IconData icon;
  final String text;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
        child: Material(
          color: color.withValues(alpha: 0.15),
          borderRadius: BorderRadius.circular(14),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            onTap: onTap,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              child: Row(children: [
                Icon(icon, color: color, size: 20),
                const SizedBox(width: 10),
                Expanded(child: Text(text, style: TextStyle(color: color, fontSize: 13, fontWeight: FontWeight.w600))),
                if (onTap != null) Icon(Icons.chevron_right_rounded, color: color, size: 20),
              ]),
            ),
          ),
        ),
      );
}

/// Bandeau rouge tant que admin/admin sert, et bandeau de reconnexion. Une coupure très courte
/// (retour dans l'app, borne Wi-Fi changée) ne montre rien : l'écran ne sursaute pas pour rien.
class SessionBanners extends StatefulWidget {
  const SessionBanners({super.key, required this.client, this.onCredentials});
  final HomeSmartClient client;

  /// Mène au changement des identifiants.
  final VoidCallback? onCredentials;

  @override
  State<SessionBanners> createState() => _SessionBannersState();
}

class _SessionBannersState extends State<SessionBanners> {
  static const _patience = Duration(milliseconds: 1500);
  Timer? _timer;
  bool _shown = false;

  @override
  void initState() {
    super.initState();
    widget.client.addListener(_check);
    _check();
  }

  @override
  void dispose() {
    widget.client.removeListener(_check);
    _timer?.cancel();
    super.dispose();
  }

  bool get _cut {
    final c = widget.client;
    return c.state.phase == LinkPhase.offline || (c.state.phase == LinkPhase.connecting && c.welcome != null);
  }

  void _check() {
    if (!_cut) {
      _timer?.cancel();
      _timer = null;
      _shown = false;
    } else if (!_shown) {
      _timer ??= Timer(_patience, () {
        if (mounted) {
          setState(() => _shown = true);
        }
      });
    }
  }

  @override
  Widget build(BuildContext context) => Watch(
        widget.client,
        select: () => (widget.client.welcome?.defaultCredentials ?? false, widget.client.state.phase, widget.client.state.reason),
        builder: (context, seen) {
          final (byDefault, _, reason) = seen;
          return AnimatedSize(
            duration: const Duration(milliseconds: 220),
            curve: Curves.easeOutCubic,
            alignment: Alignment.topCenter,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              if (byDefault)
                StatusBanner(
                  key: const Key('default-credentials'),
                  color: Palette.crit,
                  icon: Icons.warning_amber_rounded,
                  text: widget.onCredentials == null ? 'Identifiants admin / admin encore en service : change-les dans Compte.' : 'Identifiants admin / admin encore en service : change-les.',
                  onTap: widget.onCredentials,
                ),
              if (_shown && _cut)
                StatusBanner(
                  color: Palette.warn,
                  icon: Icons.cloud_off_rounded,
                  text: reason == null || reason == 'en pause' ? 'Reconnexion au serveur…' : 'Reconnexion au serveur… ($reason)',
                ),
              // L'écran défile sous le bandeau sans le toucher.
              SizedBox(width: double.infinity, height: byDefault || (_shown && _cut) ? 8 : 0),
            ]),
          );
        },
      );
}

/// Demande de confirmation ; `true` si l'utilisateur accepte.
Future<bool> confirm(BuildContext context, {required String title, required String message, required String action, bool danger = false}) async {
  final ok = await showDialog<bool>(
    context: context,
    builder: (c) => AlertDialog(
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

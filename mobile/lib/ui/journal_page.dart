/// Journal : entrées avec leur auteur, filtre « alertes seulement », mise à jour en direct.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import 'common.dart';
import 'theme.dart';

class JournalPage extends StatefulWidget {
  const JournalPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<JournalPage> createState() => _JournalPageState();
}

class _JournalPageState extends State<JournalPage> {
  bool _alertsOnly = false;

  HomeSmartClient get client => widget.client;

  static const _days = ['lundi', 'mardi', 'mercredi', 'jeudi', 'vendredi', 'samedi', 'dimanche'];
  static const _months = ['janvier', 'février', 'mars', 'avril', 'mai', 'juin', 'juillet', 'août', 'septembre', 'octobre', 'novembre', 'décembre'];

  String _day(DateTime d) {
    final now = DateTime.now();
    final today = DateTime(now.year, now.month, now.day);
    final that = DateTime(d.year, d.month, d.day);
    final diff = today.difference(that).inDays;
    if (diff == 0) {
      return 'Aujourd\'hui';
    }
    if (diff == 1) {
      return 'Hier';
    }
    final label = '${_days[d.weekday - 1]} ${d.day} ${_months[d.month - 1]}';
    return d.year == now.year ? label : '$label ${d.year}';
  }

  @override
  Widget build(BuildContext context) {
    // L'onglet est affiché : les alertes sont lues (après le dessin, pas pendant).
    WidgetsBinding.instance.addPostFrameCallback((_) => client.markAlertsSeen());
    if (!client.journalLoaded) {
      return const Waiting('Lecture du journal…');
    }
    final entries = _alertsOnly ? client.journal.where((e) => e.important).toList() : client.journal;
    final rows = <Widget>[];
    String? lastDay;
    for (final e in entries) {
      final day = _day(e.at);
      if (day != lastDay) {
        rows.add(Padding(
          padding: const EdgeInsets.fromLTRB(18, 16, 18, 6),
          child: Text(day[0].toUpperCase() + day.substring(1), style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w600)),
        ));
        lastDay = day;
      }
      rows.add(_row(e));
    }
    return Column(children: [
      Padding(
        padding: const EdgeInsets.fromLTRB(14, 8, 14, 0),
        child: Row(children: [
          FilterChip(
            key: const Key('alerts-only'),
            label: const Text('Alertes seulement'),
            selected: _alertsOnly,
            onSelected: (v) => setState(() => _alertsOnly = v),
          ),
          const Spacer(),
          Text('${entries.length} entrée${entries.length > 1 ? 's' : ''}', style: const TextStyle(color: Palette.faint, fontSize: 12)),
        ]),
      ),
      Expanded(
        child: RefreshIndicator(
          onRefresh: client.syncJournal,
          child: entries.isEmpty
              ? ListView(children: const [SizedBox(height: 120), Center(child: Text('Rien à afficher', style: TextStyle(color: Palette.muted)))])
              : ListView(key: const Key('journal-list'), padding: const EdgeInsets.only(bottom: 24), children: rows),
        ),
      ),
    ]);
  }

  Widget _row(JournalEntry e) {
    final color = switch (e.level) {
      Level.critical => Palette.crit,
      Level.warning => Palette.warn,
      Level.info => Palette.faint,
    };
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 3),
      child: Container(
        padding: const EdgeInsets.fromLTRB(12, 10, 12, 10),
        decoration: BoxDecoration(
          color: e.important ? color.withValues(alpha: 0.08) : Palette.surface,
          borderRadius: BorderRadius.circular(12),
          border: Border(left: BorderSide(color: color, width: 3)),
        ),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          SizedBox(width: 44, child: Text('${two(e.at.hour)}:${two(e.at.minute)}', style: const TextStyle(color: Palette.muted, fontSize: 13, fontFeatures: [FontFeature.tabularFigures()]))),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Text(e.deviceName.isEmpty ? e.message : '${e.deviceName} — ${e.message}', style: const TextStyle(fontSize: 14)),
              const SizedBox(height: 3),
              Text(e.who, style: const TextStyle(color: Palette.faint, fontSize: 12)),
            ]),
          ),
        ]),
      ),
    );
  }
}

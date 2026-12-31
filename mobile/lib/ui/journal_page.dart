/// Journal : entrées avec leur auteur, filtre « Alertes », mise à jour en direct.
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
    final weekday = _days[d.weekday - 1];
    final label = '${weekday[0].toUpperCase()}${weekday.substring(1)} ${d.day} ${_months[d.month - 1]}';
    return d.year == now.year ? label : '$label ${d.year}';
  }

  @override
  Widget build(BuildContext context) {
    // L'onglet est affiché : les alertes sont lues (après le dessin, pas pendant).
    WidgetsBinding.instance.addPostFrameCallback((_) => client.markAlertsSeen());
    if (!client.journalLoaded) {
      return const Waiting('Lecture du journal…');
    }
    // Une copie : les lignes sont fabriquées au fil du défilement, et le client modifie sa liste.
    final entries = [for (final e in client.journal) if (!_alertsOnly || e.important) e];
    return RefreshIndicator(
      onRefresh: client.syncJournal,
      child: CustomScrollView(
        key: const Key('journal-list'),
        physics: const AlwaysScrollableScrollPhysics(),
        slivers: [
          const SliverToBoxAdapter(child: PageTitle('Journal')),
          SliverToBoxAdapter(
            child: Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 20, 0),
              child: Row(children: [
                SegmentedButton<bool>(
                  key: const Key('alerts-only'),
                  showSelectedIcon: false,
                  segments: const [ButtonSegment(value: false, label: Text('Tout')), ButtonSegment(value: true, label: Text('Alertes'))],
                  selected: {_alertsOnly},
                  onSelectionChanged: (s) => setState(() => _alertsOnly = s.first),
                ),
                const Spacer(),
                Text('${entries.length} entrée${entries.length > 1 ? 's' : ''}', style: const TextStyle(color: Palette.faint, fontSize: 13)),
              ]),
            ),
          ),
          if (entries.isEmpty)
            SliverToBoxAdapter(
              child: Padding(
                padding: const EdgeInsets.only(top: 96),
                child: Text(_alertsOnly ? 'Aucune alerte' : 'Rien à afficher', textAlign: TextAlign.center, style: const TextStyle(color: Palette.muted)),
              ),
            ),
          // Seules les lignes à l'écran sont fabriquées ; le jour s'écrit au-dessus de sa première.
          SliverList.builder(
            itemCount: entries.length,
            itemBuilder: (_, i) {
              final first = i == 0 || !_sameDay(entries[i].at, entries[i - 1].at);
              return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                if (first) SectionTitle(_day(entries[i].at)),
                _row(entries[i], line: i + 1 < entries.length && _sameDay(entries[i].at, entries[i + 1].at)),
              ]);
            },
          ),
          const SliverPadding(padding: EdgeInsets.only(bottom: 28)),
        ],
      ),
    );
  }

  static bool _sameDay(DateTime a, DateTime b) => a.year == b.year && a.month == b.month && a.day == b.day;

  /// Une entrée : une ligne simple ; une alerte ressort sur un fond de sa couleur.
  Widget _row(JournalEntry e, {required bool line}) {
    final color = switch (e.level) {
      Level.critical => Palette.crit,
      Level.warning => Palette.warn,
      Level.info => Palette.faint,
    };
    return Container(
      margin: const EdgeInsets.symmetric(horizontal: 12),
      padding: const EdgeInsets.fromLTRB(8, 11, 8, 11),
      decoration: BoxDecoration(
        color: e.important ? color.withValues(alpha: 0.1) : null,
        borderRadius: e.important ? BorderRadius.circular(12) : null,
        border: !e.important && line ? const Border(bottom: BorderSide(color: Palette.line)) : null,
      ),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        SizedBox(width: 48, child: Text('${two(e.at.hour)}:${two(e.at.minute)}', style: const TextStyle(color: Palette.muted, fontSize: 13, height: 1.5, fontFeatures: [FontFeature.tabularFigures()]))),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text.rich(
              TextSpan(children: [
                if (e.deviceName.isNotEmpty) TextSpan(text: '${e.deviceName}  ', style: TextStyle(fontWeight: FontWeight.w700, color: e.important ? color : null)),
                TextSpan(text: e.shown),
              ]),
              style: const TextStyle(fontSize: 14.5, height: 1.35),
            ),
            const SizedBox(height: 2),
            Text(e.who, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: Palette.faint, fontSize: 12.5)),
          ]),
        ),
      ]),
    );
  }
}

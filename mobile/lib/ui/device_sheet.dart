/// Panneau d'un appareil, ouvert depuis sa tuile : marche/arrêt, chaque sortie d'une multiprise,
/// luminosité, volet, mesures, minuterie, défauts.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import 'common.dart';
import 'power.dart';
import 'theme.dart';
import 'tile.dart';

IconData deviceIcon(String kind) => switch (kind) {
      'plug' => Icons.power_rounded,
      'switch' => Icons.electrical_services_rounded,
      'light' => Icons.lightbulb_rounded,
      'cover' => Icons.blinds_rounded,
      'vacuum' => Icons.cleaning_services_rounded,
      _ => Icons.devices_other_rounded,
    };

Future<void> showDeviceSheet(BuildContext context, HomeSmartClient client, PowerDesk desk, String id) => showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      useSafeArea: true,
      builder: (_) => DeviceSheet(client: client, desk: desk, id: id),
    );

class DeviceSheet extends StatelessWidget {
  const DeviceSheet({super.key, required this.client, required this.desk, required this.id});
  final HomeSmartClient client;
  final PowerDesk desk;
  final String id;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: Listenable.merge([client, desk]),
        builder: (context, _) {
          final d = client.devices.where((d) => d.id == id).firstOrNull;
          return SingleChildScrollView(
            key: const Key('device-sheet'),
            padding: EdgeInsets.fromLTRB(22, 0, 22, 24 + MediaQuery.viewPaddingOf(context).bottom),
            child: d == null
                ? const Padding(padding: EdgeInsets.all(24), child: Text('Cet appareil n\'est plus là.', textAlign: TextAlign.center, style: TextStyle(color: Palette.muted)))
                : Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: _content(context, d)),
          );
        },
      );

  List<Widget> _content(BuildContext context, DeviceBrief d) {
    final on = d.online && desk.lit(d);
    final single = d.outputs.length == 1 ? d.outputs.first : null;
    final measures = [
      if (d.todayWh != null) ('Aujourd\'hui', energy(d.todayWh!)),
      if (d.voltageV != null) ('Tension', '${fr(d.voltageV!, 0)} V'),
      if (d.currentA != null && d.currentA! > 0) ('Courant', '${fr(d.currentA!, 2)} A'),
    ];
    return [
      Row(children: [
        TweenAnimationBuilder<double>(
          tween: Tween(end: on ? 1 : 0),
          duration: const Duration(milliseconds: 260),
          curve: Curves.easeOutCubic,
          builder: (_, t, _) => Bubble(icon: deviceIcon(d.kind), lit: t, size: 48, faded: d.online ? 1 : 0.6),
        ),
        const SizedBox(width: 14),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(d.name, style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700), maxLines: 2, overflow: TextOverflow.ellipsis),
            Text(d.room == null || d.room!.isEmpty ? d.kindLabel : '${d.room}, ${d.kindLabel.toLowerCase()}', style: const TextStyle(color: Palette.muted)),
          ]),
        ),
      ]),
      const SizedBox(height: 20),
      if (!d.online) _note(Icons.cloud_off_rounded, Palette.off, d.error ?? 'Hors ligne : l\'appareil ne répond pas. Vérifie qu\'il est branché et sur le réseau.'),
      for (final f in d.faults) _note(Icons.warning_amber_rounded, Palette.warn, f),
      if (single != null) PowerSwitch(key: Key('switch-${d.id}-${single.dp}'), on: desk.isOn(d, single), onChanged: d.online ? (v) => unawaited(desk.power(context, d, [single], v)) : null),
      if (d.outputs.length > 1) ...[
        for (final o in d.outputs)
          SwitchListTile(
            key: Key('switch-${d.id}-${o.dp}'),
            contentPadding: EdgeInsets.zero,
            title: Text(o.label),
            value: desk.isOn(d, o),
            onChanged: d.online ? (v) => unawaited(desk.power(context, d, [o], v)) : null,
          ),
        const SizedBox(height: 8),
        Row(children: [
          for (final (label, value) in const [('Tout éteindre', false), ('Tout allumer', true)]) ...[
            if (value) const SizedBox(width: 10),
            Expanded(
              child: OutlinedButton(
                style: OutlinedButton.styleFrom(foregroundColor: Palette.text),
                onPressed: d.online ? () => unawaited(desk.power(context, d, d.outputs, value)) : null,
                child: Text(label),
              ),
            ),
          ],
        ]),
      ],
      if (d.cover != null && d.online) _cover(context, d, d.cover!),
      // Le curseur entre et sort en douceur avec la lampe.
      AnimatedSize(
        duration: const Duration(milliseconds: 220),
        curve: Curves.easeOutCubic,
        alignment: Alignment.topCenter,
        child: d.brightness != null && on
            ? Padding(
                padding: const EdgeInsets.only(top: 20),
                child: _Brightness(key: Key('brightness-${d.id}'), range: d.brightness!, onDone: (v) => unawaited(desk.set(context, d, {d.brightness!.dp: v.round()}))),
              )
            : const SizedBox(width: double.infinity),
      ),
      if (d.powerW != null && d.online)
        Padding(
          padding: const EdgeInsets.only(top: 22),
          child: Text(watts(d.powerW!), style: const TextStyle(fontSize: 40, height: 1.1, fontWeight: FontWeight.w400, fontFeatures: [FontFeature.tabularFigures()])),
        ),
      if (measures.isNotEmpty) ...[
        const SizedBox(height: 14),
        Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          for (final (label, value) in measures)
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(label, style: const TextStyle(color: Palette.muted, fontSize: 13)),
                const SizedBox(height: 2),
                Text(value, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600)),
              ]),
            ),
        ]),
      ],
      if (d.countdownLeft != null) Padding(padding: const EdgeInsets.only(top: 18), child: Text('Minuterie : bascule dans ${duration(d.countdownLeft!)}', style: const TextStyle(color: Palette.sun))),
      if (d.outputs.isEmpty && d.cover == null && d.online && d.summary.isNotEmpty) Text(d.summary, style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600)),
    ];
  }

  Widget _note(IconData icon, Color color, String text) => Container(
        margin: const EdgeInsets.only(bottom: 14),
        padding: const EdgeInsets.all(14),
        decoration: BoxDecoration(color: color.withValues(alpha: 0.12), borderRadius: BorderRadius.circular(14)),
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Icon(icon, size: 20, color: color),
          const SizedBox(width: 10),
          Expanded(child: Text(text)),
        ]),
      );

  Widget _cover(BuildContext context, DeviceBrief d, CoverInfo c) => Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        if (d.summary.isNotEmpty) Padding(padding: const EdgeInsets.only(bottom: 14), child: Text(d.summary, style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600))),
        Row(children: [
          for (final (label, cmd, icon) in const [('Ouvrir', 'open', Icons.keyboard_arrow_up_rounded), ('Stop', 'stop', Icons.stop_rounded), ('Fermer', 'close', Icons.keyboard_arrow_down_rounded)])
            Expanded(
              child: Padding(
                padding: EdgeInsets.only(left: cmd == 'open' ? 0 : 8),
                child: FilledButton(
                  style: FilledButton.styleFrom(
                    backgroundColor: Palette.raised,
                    foregroundColor: c.state == cmd && cmd != 'stop' ? Palette.accent : Palette.text,
                    padding: const EdgeInsets.symmetric(vertical: 12),
                  ),
                  onPressed: () => unawaited(desk.set(context, d, {c.dp: cmd})),
                  child: Column(mainAxisSize: MainAxisSize.min, children: [Icon(icon, size: 26), const SizedBox(height: 2), Text(label)]),
                ),
              ),
            ),
        ]),
      ]);
}

/// Luminosité : une seule commande, envoyée au lâcher.
class _Brightness extends StatefulWidget {
  const _Brightness({super.key, required this.range, required this.onDone});
  final RangeValue range;
  final ValueChanged<double> onDone;

  @override
  State<_Brightness> createState() => _BrightnessState();
}

class _BrightnessState extends State<_Brightness> {
  /// Valeur choisie, gardée jusqu'à ce que la lampe annonce la sienne.
  double? _chosen;
  bool _dragging = false;

  @override
  void didUpdateWidget(_Brightness old) {
    super.didUpdateWidget(old);
    if (!_dragging && old.range.value != widget.range.value) {
      _chosen = null;
    }
  }

  @override
  Widget build(BuildContext context) {
    final r = widget.range;
    final v = (_chosen ?? r.value).clamp(r.min, r.max).toDouble();
    final span = r.max - r.min;
    final pct = ((v - r.min) / (span == 0 ? 1 : span) * 100).round().clamp(1, 100);
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Row(children: [
        const Expanded(child: Text('Luminosité')),
        Text('$pct %', style: const TextStyle(fontWeight: FontWeight.w600, fontFeatures: [FontFeature.tabularFigures()])),
      ]),
      const SizedBox(height: 6),
      SliderTheme(
        data: SliderTheme.of(context).copyWith(trackHeight: 14, activeTrackColor: Palette.sun, thumbColor: Palette.sun, overlayColor: Palette.sun.withValues(alpha: 0.14), padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 10)),
        child: Slider(
          value: v,
          min: r.min,
          max: r.max,
          onChanged: (x) => setState(() {
            _dragging = true;
            _chosen = x;
          }),
          onChangeEnd: (x) {
            setState(() => _dragging = false);
            widget.onDone(x);
          },
        ),
      ),
    ]);
  }
}

/// Appareils, classés par pièce : marche/arrêt (chaque sortie d'une multiprise), mesures,
/// consommation du jour, luminosité, volets. Garde-fous : confirmation avant d'allumer si l'appareil
/// la demande, et avant de couper la prise qui alimente le PC du serveur.
library;

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import 'common.dart';
import 'freebox_page.dart';
import 'ha_add.dart';
import 'ha_page.dart';
import 'net_page.dart';
import 'theme.dart';

class DevicesPage extends StatefulWidget {
  const DevicesPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<DevicesPage> createState() => _DevicesPageState();
}

class _DevicesPageState extends State<DevicesPage> {
  /// Commandes en cours : (appareil, DP) → valeur demandée (affichée tout de suite).
  final Map<(String, String), bool> _pending = {};

  HomeSmartClient get client => widget.client;

  @override
  Widget build(BuildContext context) {
    final devices = client.devices;
    if (!client.devicesLoaded) {
      return const Waiting('Lecture des appareils…');
    }
    // Appareils des intégrations Home Assistant, à leur place dans les pièces.
    final extra = [for (final d in client.haDevices) if (!d.hidden) d];
    if (devices.isEmpty && extra.isEmpty) {
      return RefreshIndicator(
        onRefresh: client.refresh,
        child: ListView(padding: const EdgeInsets.symmetric(horizontal: 14), children: [
          const SizedBox(height: 120),
          const Icon(Icons.devices_other_rounded, size: 48, color: Palette.faint),
          const SizedBox(height: 12),
          const Text('Aucun appareil sur ce serveur.\nAjoute-les depuis le client de bureau.', textAlign: TextAlign.center, style: TextStyle(color: Palette.muted)),
          if (_networks) Padding(padding: const EdgeInsets.only(top: 14), child: NetCard(client: client)),
          if (_integrations) Padding(padding: const EdgeInsets.only(top: 28), child: HaAddCard(client: client)),
        ]),
      );
    }
    final rooms = <String, List<DeviceBrief>>{};
    for (final d in devices) {
      rooms.putIfAbsent(d.room ?? '', () => []).add(d);
    }
    final more = <String, List<HaDevice>>{};
    for (final d in extra) {
      rooms.putIfAbsent(d.room ?? '', () => []);
      more.putIfAbsent(d.room ?? '', () => []).add(d);
    }
    final names = rooms.keys.toList()
      ..sort((a, b) {
        if (a.isEmpty != b.isEmpty) {
          return a.isEmpty ? 1 : -1;
        }
        return a.toLowerCase().compareTo(b.toLowerCase());
      });
    return RefreshIndicator(
      onRefresh: client.refresh,
      child: ListView(
        key: const Key('devices-list'),
        padding: const EdgeInsets.fromLTRB(14, 8, 14, 24),
        children: [
          for (final room in names) ...[
            Padding(
              padding: const EdgeInsets.fromLTRB(4, 14, 4, 8),
              child: Text(room.isEmpty ? 'Sans pièce' : room, style: const TextStyle(color: Palette.muted, fontWeight: FontWeight.w600, letterSpacing: 0.3)),
            ),
            for (final d in rooms[room]!) Padding(padding: const EdgeInsets.only(bottom: 10), child: _card(d)),
            for (final d in more[room] ?? const <HaDevice>[]) Padding(padding: const EdgeInsets.only(bottom: 10), child: HaDeviceCard(client: client, device: d)),
          ],
          if (client.freeboxPaired) Padding(padding: const EdgeInsets.only(top: 14), child: FreeboxCard(client: client)),
          if (_networks) Padding(padding: const EdgeInsets.only(top: 14), child: NetCard(client: client)),
          if (_integrations) Padding(padding: const EdgeInsets.only(top: 14), child: HaAddCard(client: client)),
        ],
      ),
    );
  }

  /// Le module sert déjà, ou ce compte peut l'installer.
  bool get _integrations => client.haSupported && (client.ha.state != 'absent' || client.can(Perm.settings));

  /// Un réseau sert déjà, ou ce compte peut en ajouter un.
  bool get _networks => client.nets.any((n) => n.state != 'absent' || client.can(Perm.settings));

  bool _isOn(DeviceBrief d, Output o) => _pending[(d.id, o.dp)] ?? o.on;

  Future<void> _power(DeviceBrief d, List<Output> outputs, bool on) async {
    if (!client.can(Perm.control)) {
      toast(context, 'Ton compte ne peut pas commander les appareils');
      return;
    }
    if (on && d.confirmOn) {
      final ok = await confirm(context, title: 'Allumer « ${d.name} » ?', message: 'Cet appareil demande une confirmation avant d\'être allumé (garde-fou).', action: 'Allumer');
      if (!ok || !mounted) {
        return;
      }
    }
    if (!on && d.powersPc) {
      final ok = await confirm(
        context,
        title: 'Couper « ${d.name} » ?',
        message: 'Cette prise alimente le PC du serveur HomeSmart : le couper l\'éteint aussi, et plus rien ne pourra être commandé jusqu\'à son redémarrage.',
        action: 'Couper quand même',
        danger: true,
      );
      if (!ok) {
        return;
      }
    }
    if (!mounted) {
      return;
    }
    setState(() {
      for (final o in outputs) {
        _pending[(d.id, o.dp)] = on;
      }
    });
    try {
      for (final o in outputs) {
        await client.power(d.id, on, o.dp);
      }
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    } finally {
      // L'état réel arrive avec la prochaine lecture ; la valeur demandée reste affichée d'ici là.
      await Future<void>.delayed(const Duration(milliseconds: 900));
      if (mounted) {
        setState(() {
          for (final o in outputs) {
            _pending.remove((d.id, o.dp));
          }
        });
      }
    }
  }

  Future<void> _set(DeviceBrief d, Map<String, Object?> dps) async {
    if (!client.can(Perm.control)) {
      toast(context, 'Ton compte ne peut pas commander les appareils');
      return;
    }
    try {
      await client.setDps(d.id, dps);
    } on CallError catch (e) {
      if (mounted) {
        toast(context, e.message);
      }
    }
  }

  static IconData _icon(String kind) => switch (kind) {
        'plug' => Icons.power_rounded,
        'switch' => Icons.electrical_services_rounded,
        'light' => Icons.lightbulb_rounded,
        'cover' => Icons.blinds_rounded,
        'vacuum' => Icons.cleaning_services_rounded,
        _ => Icons.devices_other_rounded,
      };

  Widget _card(DeviceBrief d) {
    final single = d.outputs.length == 1 ? d.outputs.first : null;
    final on = d.outputs.isEmpty ? d.on : d.outputs.any((o) => _isOn(d, o));
    final lit = d.online && on;
    final measures = <String>[
      if (d.powerW != null) watts(d.powerW!),
      if (d.currentA != null && d.currentA! > 0) '${fr(d.currentA!, 2)} A',
      if (d.voltageV != null) '${fr(d.voltageV!, 0)} V',
      if (d.todayWh != null) 'aujourd\'hui ${energy(d.todayWh!)}',
    ];
    return Card(
      key: Key('device-${d.id}'),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(14, 12, 10, 12),
        child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
          Row(children: [
            Container(
              width: 42,
              height: 42,
              decoration: BoxDecoration(color: lit ? Palette.accent.withValues(alpha: 0.18) : Palette.raised, borderRadius: BorderRadius.circular(12)),
              child: Icon(_icon(d.kind), color: lit ? Palette.accent : Palette.muted),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(d.name, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600), maxLines: 1, overflow: TextOverflow.ellipsis),
                const SizedBox(height: 2),
                Row(children: [
                  Container(width: 7, height: 7, decoration: BoxDecoration(shape: BoxShape.circle, color: d.online ? const Color(0xFF3DDC97) : Palette.faint)),
                  const SizedBox(width: 6),
                  Expanded(
                    child: Text(d.summary.isEmpty ? d.kindLabel : d.summary,
                        style: TextStyle(color: d.online ? Palette.muted : Palette.faint, fontSize: 13), maxLines: 1, overflow: TextOverflow.ellipsis),
                  ),
                ]),
              ]),
            ),
            if (single != null)
              Switch(
                key: Key('switch-${d.id}-${single.dp}'),
                value: _isOn(d, single),
                onChanged: d.online ? (v) => _power(d, [single], v) : null,
              ),
          ]),
          if (measures.isNotEmpty) ...[
            const SizedBox(height: 10),
            Text(measures.join('  ·  '), style: const TextStyle(color: Palette.text, fontSize: 13)),
          ],
          if (d.outputs.length > 1) ..._outputs(d),
          if (d.brightness != null && d.online && on) _brightness(d, d.brightness!),
          if (d.cover != null && d.online) _cover(d, d.cover!),
          if (d.countdownLeft != null) ...[
            const SizedBox(height: 8),
            Text('Minuterie : bascule dans ${duration(d.countdownLeft!)}', style: const TextStyle(color: Palette.sun, fontSize: 13)),
          ],
          if (d.faults.isNotEmpty) ...[
            const SizedBox(height: 8),
            Wrap(spacing: 6, runSpacing: 6, children: [
              for (final f in d.faults)
                Chip(
                  label: Text(f, style: const TextStyle(fontSize: 12, color: Palette.warn)),
                  backgroundColor: Palette.warn.withValues(alpha: 0.12),
                  side: BorderSide.none,
                  visualDensity: VisualDensity.compact,
                ),
            ]),
          ],
        ]),
      ),
    );
  }

  List<Widget> _outputs(DeviceBrief d) => [
        const SizedBox(height: 6),
        for (final o in d.outputs)
          Row(children: [
            const SizedBox(width: 54),
            Expanded(child: Text(o.label, style: const TextStyle(color: Palette.text))),
            Switch(key: Key('switch-${d.id}-${o.dp}'), value: _isOn(d, o), onChanged: d.online ? (v) => _power(d, [o], v) : null),
          ]),
        Row(mainAxisAlignment: MainAxisAlignment.end, children: [
          TextButton(onPressed: d.online ? () => _power(d, d.outputs, true) : null, child: const Text('Tout allumer')),
          TextButton(onPressed: d.online ? () => _power(d, d.outputs, false) : null, child: const Text('Tout éteindre')),
        ]),
      ];

  Widget _brightness(DeviceBrief d, RangeValue b) => Padding(
        padding: const EdgeInsets.only(top: 6),
        child: _LevelSlider(
          key: Key('brightness-${d.id}'),
          range: b,
          onDone: (v) => _set(d, {b.dp: v.round()}),
        ),
      );

  Widget _cover(DeviceBrief d, CoverInfo c) => Padding(
        padding: const EdgeInsets.only(top: 10),
        child: Row(children: [
          for (final (label, cmd, icon) in const [('Ouvrir', 'open', Icons.keyboard_arrow_up_rounded), ('Stop', 'stop', Icons.stop_rounded), ('Fermer', 'close', Icons.keyboard_arrow_down_rounded)])
            Expanded(
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 3),
                child: OutlinedButton.icon(
                  style: OutlinedButton.styleFrom(
                    foregroundColor: c.state == cmd && cmd != 'stop' ? Palette.accent : Palette.text,
                    side: BorderSide(color: c.state == cmd && cmd != 'stop' ? Palette.accent : Palette.line),
                  ),
                  onPressed: () => _set(d, {c.dp: cmd}),
                  icon: Icon(icon, size: 18),
                  label: Text(label),
                ),
              ),
            ),
        ]),
      );
}

/// Curseur qui n'envoie sa valeur qu'au lâcher (une commande, pas cent).
class _LevelSlider extends StatefulWidget {
  const _LevelSlider({super.key, required this.range, required this.onDone});
  final RangeValue range;
  final ValueChanged<double> onDone;

  @override
  State<_LevelSlider> createState() => _LevelSliderState();
}

class _LevelSliderState extends State<_LevelSlider> {
  double? _dragging;

  @override
  Widget build(BuildContext context) {
    final r = widget.range;
    final v = (_dragging ?? r.value).clamp(r.min, r.max).toDouble();
    final pct = ((v - r.min) / ((r.max - r.min) == 0 ? 1 : (r.max - r.min)) * 100).round().clamp(1, 100);
    return Row(children: [
      const SizedBox(width: 4),
      const Icon(Icons.brightness_low_rounded, size: 18, color: Palette.muted),
      Expanded(
        child: Slider(
          value: v,
          min: r.min,
          max: r.max,
          onChanged: (x) => setState(() => _dragging = x),
          onChangeEnd: (x) {
            widget.onDone(x);
            setState(() => _dragging = null);
          },
        ),
      ),
      SizedBox(width: 44, child: Text('$pct %', textAlign: TextAlign.right, style: const TextStyle(color: Palette.muted, fontSize: 13))),
    ]);
  }
}

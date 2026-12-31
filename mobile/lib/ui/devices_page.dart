/// Maison : les appareils en tuiles, classés par pièce comme sur le bureau. Un appui allume ou
/// éteint ; « … » ou un appui long ouvre le détail. Une multiprise s'ouvre toujours : un seul appui
/// ne doit pas couper toutes ses sorties.
library;

import 'dart:async';
import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import 'common.dart';
import 'device_sheet.dart';
import 'freebox_page.dart';
import 'ha_add.dart';
import 'ha_page.dart';
import 'net_page.dart';
import 'power.dart';
import 'theme.dart';
import 'tile.dart';
import 'watch.dart';

/// Ce que montre une tuile. Deux relevés qui donnent la même ne redessinent rien.
typedef _Face = ({IconData icon, String name, String state, bool lit, bool online, bool alert, bool switches});

class DevicesPage extends StatefulWidget {
  const DevicesPage({super.key, required this.client});
  final HomeSmartClient client;

  @override
  State<DevicesPage> createState() => _DevicesPageState();
}

class _DevicesPageState extends State<DevicesPage> {
  late final _desk = PowerDesk(widget.client);

  HomeSmartClient get client => widget.client;

  @override
  void dispose() {
    _desk.dispose();
    super.dispose();
  }

  DeviceBrief? _device(String id) => client.devices.where((d) => d.id == id).firstOrNull;
  HaDevice? _ha(String id) => client.haDevices.where((d) => d.id == id).firstOrNull;

  /// Une nouvelle mesure arrive toutes les secondes ou presque : seule la tuile concernée se
  /// redessine. La page elle-même ne le fait que si un appareil apparaît, disparaît ou change de pièce.
  late final _news = Listenable.merge([client, _desk]);

  /// Les tuiles dans l'ordre du serveur (sorte, identifiant, pièce), en texte pour être comparées.
  String _layout() => jsonEncode([
        for (final d in client.devices) [false, d.id, d.room ?? ''],
        // Appareils des intégrations et des réseaux, à leur place dans les pièces.
        for (final d in client.haDevices) if (!d.hidden) [true, d.id, d.room ?? ''],
      ]);

  @override
  Widget build(BuildContext context) => Watch(client, select: () => (client.devicesLoaded, _layout()), builder: (context, v) => v.$1 ? _home(context, v.$2) : const TilesLoading());

  Widget _home(BuildContext context, String layout) {
    final rooms = <String, List<(bool, String)>>{};
    for (final [ha as bool, id as String, room as String] in (jsonDecode(layout) as List).cast<List<Object?>>()) {
      rooms.putIfAbsent(room, () => []).add((ha, id));
    }
    final names = rooms.keys.toList()
      ..sort((a, b) {
        if (a.isEmpty != b.isEmpty) {
          return a.isEmpty ? 1 : -1;
        }
        return a.toLowerCase().compareTo(b.toLowerCase());
      });
    final grid = tileGrid(context);
    return RefreshIndicator(
      onRefresh: client.refresh,
      child: CustomScrollView(
        key: const Key('devices-list'),
        physics: const AlwaysScrollableScrollPhysics(),
        slivers: [
          SliverToBoxAdapter(child: Watch(_news, select: () => rooms.isEmpty ? null : _sentence(), builder: (_, sentence) => PageTitle('Maison', sentence: sentence))),
          if (rooms.isEmpty)
            const SliverToBoxAdapter(
              child: Padding(
                padding: EdgeInsets.fromLTRB(24, 72, 24, 40),
                child: Column(children: [
                  Icon(Icons.devices_other_rounded, size: 48, color: Palette.faint),
                  SizedBox(height: 12),
                  Text('Aucun appareil sur ce serveur.\nAjoute-les depuis le client de bureau.', textAlign: TextAlign.center, style: TextStyle(color: Palette.muted)),
                ]),
              ),
            ),
          for (final room in names) ...[
            SliverToBoxAdapter(child: SectionTitle(room.isEmpty ? 'Sans pièce' : room)),
            SliverPadding(
              padding: const EdgeInsets.symmetric(horizontal: 16),
              sliver: SliverGrid.builder(
                gridDelegate: grid,
                itemCount: rooms[room]!.length,
                itemBuilder: (_, i) {
                  final (ha, id) = rooms[room]![i];
                  return ha
                      ? Watch(_news, key: Key('ha-$id'), select: () => _haFace(id), builder: (_, face) => _tile(face, onTap: () => _haTap(id), onMore: () => _haOpen(id), moreKey: Key('ha-more-$id')))
                      : Watch(_news, key: Key('device-$id'), select: () => _face(id), builder: (_, face) => _tile(face, onTap: () => _tap(id), onMore: () => _details(id), moreKey: Key('more-$id')));
                },
              ),
            ),
          ],
          SliverToBoxAdapter(
            child: Watch(
              client,
              select: () => (client.freeboxPaired, client.nets, client.ha, client.haSupported, client.welcome),
              builder: (_, _) {
                final services = [
                  if (client.freeboxPaired) FreeboxRow(client: client),
                  if (_networks) NetRows(client: client),
                  if (_integrations) HaAddRow(client: client),
                ];
                return services.isEmpty
                    ? const SizedBox.shrink()
                    : Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        const SectionTitle('Réseaux et services'),
                        Padding(padding: const EdgeInsets.symmetric(horizontal: 16), child: Card(child: Column(children: services))),
                      ]);
              },
            ),
          ),
          const SliverPadding(padding: EdgeInsets.only(bottom: 28)),
        ],
      ),
    );
  }

  /// Le module sert déjà, ou ce compte peut l'installer.
  bool get _integrations => client.haSupported && (client.ha.state != 'absent' || client.can(Perm.settings));

  /// Un réseau sert déjà, ou ce compte peut en ajouter un.
  bool get _networks => client.nets.any((n) => n.state != 'absent' || client.can(Perm.settings));

  /// La maison en une phrase, comme sur le bureau : allumés, volets ouverts, puissance, hors ligne.
  (String, String) _sentence() {
    var (on, open, off, power, metered) = (0, 0, 0, 0.0, false);
    for (final d in client.devices) {
      if (!d.online) {
        off++;
        continue;
      }
      if (d.powerW != null) {
        metered = true;
        power += d.powerW!;
      }
      if (_desk.lit(d)) {
        d.kind == 'cover' ? open++ : on++;
      }
    }
    for (final d in client.haDevices.where((d) => !d.hidden)) {
      if (!d.online) {
        off++;
      } else if (_desk.haOn(d)) {
        switch (d.kind) {
          case 'cover' || 'valve':
            open++;
          // Une serrure ouverte ou un capteur actif n'est pas un appareil allumé.
          case 'lock' || 'sensor' || 'binary_sensor' || 'device_tracker' || 'alarm_control_panel':
            break;
          default:
            on++;
        }
      }
    }
    return (
      switch (on) { 0 => 'Tout est éteint', 1 => '1 appareil allumé', _ => '$on appareils allumés' },
      [
        if (open > 0) open == 1 ? '1 volet ouvert' : '$open volets ouverts',
        if (metered) '${watts(power)} en ce moment',
        if (off > 0) off == 1 ? '1 appareil hors ligne' : '$off appareils hors ligne',
      ].map((s) => ' · $s').join(),
    );
  }

  void _details(String id) => unawaited(showDeviceSheet(context, client, _desk, id));

  void _haOpen(String id) => unawaited(Navigator.of(context).push(MaterialPageRoute<void>(builder: (_) => HaDevicePage(client: client, id: id))));

  /// Appui sur une tuile, d'après l'état du moment (garde-fous compris).
  void _tap(String id) {
    final d = _device(id);
    if (d != null && d.online && d.outputs.length == 1) {
      unawaited(_desk.power(context, d, d.outputs, !_desk.lit(d)));
    } else if (d != null) {
      _details(id);
    }
  }

  void _haTap(String id) {
    final d = _ha(id);
    if (d != null && d.online && d.canSwitch) {
      unawaited(_desk.haPower(context, d, !_desk.haOn(d)));
    } else if (d != null) {
      _haOpen(id);
    }
  }

  _Face? _face(String id) {
    final d = _device(id);
    if (d == null) {
      return null;
    }
    final single = d.outputs.length == 1 ? d.outputs.first : null;
    final on = _desk.lit(d);
    return (icon: deviceIcon(d.kind), name: d.name, state: _state(d, single, on), lit: on, online: d.online, alert: d.online && d.faults.isNotEmpty, switches: single != null && d.online);
  }

  _Face? _haFace(String id) {
    final d = _ha(id);
    if (d == null) {
      return null;
    }
    final asked = _desk.asked(d.id);
    final state = !d.online ? 'Hors ligne' : asked != null ? (asked ? 'Allumé' : 'Éteint') : d.summary.isEmpty ? d.integration : d.summary;
    return (icon: haIcon(d.kind), name: d.name, state: state, lit: _desk.haOn(d), online: d.online, alert: false, switches: d.canSwitch && d.online);
  }

  Widget _tile(_Face? f, {required VoidCallback onTap, required VoidCallback onMore, required Key moreKey}) => f == null
      ? const SizedBox.shrink()
      : DeviceTile(icon: f.icon, name: f.name, state: f.state, lit: f.lit, online: f.online, alert: f.alert ? Palette.warn : null, onTap: onTap, onMore: f.switches ? onMore : null, moreKey: moreKey);

  /// État court : « 72 % », « 1,4 kW », « 2 sur 4 », « Éteinte », « Hors ligne »…
  String _state(DeviceBrief d, Output? single, bool on) {
    if (!d.online) {
      return 'Hors ligne';
    }
    if (d.faults.isNotEmpty) {
      return d.faults.join(', ');
    }
    if (d.outputs.length > 1) {
      final n = d.outputs.where((o) => _desk.isOn(d, o)).length;
      return n == 0 ? 'Éteinte' : '$n sur ${d.outputs.length}';
    }
    if (single != null) {
      final feminine = const ['plug', 'light', 'switch'].contains(d.kind);
      if (!on) {
        return feminine ? 'Éteinte' : 'Éteint';
      }
      // Tout juste allumé : ses mesures sont encore celles d'avant.
      final fresh = _desk.asked(d.id, single.dp) == null;
      if (fresh && d.powerW != null) {
        return watts(d.powerW!);
      }
      final b = d.brightness;
      if (fresh && b != null && b.max > b.min) {
        return '${((b.value - b.min) / (b.max - b.min) * 100).round().clamp(1, 100)} %';
      }
      return feminine ? 'Allumée' : 'Allumé';
    }
    return d.summary.isEmpty ? d.kindLabel : d.summary;
  }
}

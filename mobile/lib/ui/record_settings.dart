/// Réglages de l'enregistrement d'une caméra, et de la place réservée à toutes.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/models.dart';
import '../api/recording.dart';
import 'common.dart';
import 'theme.dart';

Future<void> showRecordSettings(BuildContext context, HomeSmartClient client, String cameraId) => showModalBottomSheet<void>(
      context: context,
      backgroundColor: Palette.surface,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (_) => Padding(padding: EdgeInsets.only(bottom: MediaQuery.viewInsetsOf(context).bottom), child: RecordSettings(client: client, cameraId: cameraId)),
    );

class RecordSettings extends StatefulWidget {
  const RecordSettings({super.key, required this.client, required this.cameraId});
  final HomeSmartClient client;
  final String cameraId;

  @override
  State<RecordSettings> createState() => _RecordSettingsState();
}

class _RecordSettingsState extends State<RecordSettings> {
  RecordingInfo? _place;
  String? _error;
  final _size = TextEditingController();
  bool _busy = false;

  HomeSmartClient get client => widget.client;

  @override
  void initState() {
    super.initState();
    client.addListener(_changed);
    unawaited(_load());
  }

  @override
  void dispose() {
    client.removeListener(_changed);
    _size.dispose();
    super.dispose();
  }

  void _changed() {
    if (mounted) {
      setState(() {});
    }
  }

  void _show(RecordingInfo p) => setState(() {
        _place = p;
        _error = null;
        _size.text = '${p.limitGb}';
      });

  Future<void> _load() async {
    try {
      final p = await client.recording();
      if (mounted) {
        _show(p);
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() => _error = e.message);
      }
    }
  }

  Future<void> _run(Future<void> Function() f) async {
    setState(() => _busy = true);
    try {
      await f();
      await client.refresh();
      if (mounted) {
        setState(() => _error = null);
      }
    } on CallError catch (e) {
      if (mounted) {
        setState(() => _error = e.message);
      }
    } finally {
      if (mounted) {
        setState(() => _busy = false);
      }
    }
  }

  Future<void> _resize() async {
    final place = _place;
    final gb = int.tryParse(_size.text.trim());
    if (place == null || gb == null || gb < 1) {
      setState(() => _error = 'Donne une taille en Go (1 au moins)');
      return;
    }
    if (gb * 1000000000 < place.used &&
        !await confirm(context,
            title: 'Effacer les plus anciennes vidéos ?', message: '${bytes(place.used)} sont déjà utilisés : ${bytes(place.used - gb * 1000000000)} seront effacés tout de suite.', action: 'Réduire', danger: true)) {
      return;
    }
    await _run(() async {
      final p = await client.setRecording({...place.settings, 'limit_gb': gb});
      if (mounted) {
        _show(p);
      }
    });
  }

  Future<void> _erase(int size, String folder) async {
    if (await confirm(context, title: 'Effacer les vidéos de cette caméra ?', message: '${bytes(size)} seront effacés définitivement.', action: 'Tout effacer', danger: true)) {
      await _run(() => client.deleteRecordings(folder));
      await _load();
    }
  }

  @override
  Widget build(BuildContext context) {
    final cam = client.cameras.where((c) => c.id == widget.cameraId).firstOrNull;
    if (cam == null) {
      return const SizedBox(height: 120, child: Center(child: Text('Caméra retirée du serveur')));
    }
    final rec = cam.rec;
    final allowed = client.can(Perm.settings) && !_busy;
    void set(String key, Object? value) => unawaited(_run(() => client.setCameraRecord(cam.id, rec.withValue(key, value))));
    final place = _place;
    final mine = place?.perCamera[cam.id];
    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
          Text('Enregistrer ${cam.name}', style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
          const SizedBox(height: 4),
          const Text('La vidéo est gardée sur le disque de HomeSmart. Quand la place réservée est pleine, les plus anciennes s\'effacent.', style: TextStyle(color: Palette.muted, fontSize: 13)),
          const SizedBox(height: 16),
          SegmentedButton<RecordMode>(
            segments: [for (final m in RecordMode.values) ButtonSegment(value: m, label: FittedBox(fit: BoxFit.scaleDown, child: Text(m.label, softWrap: false)))],
            selected: {rec.mode},
            showSelectedIcon: false,
            onSelectionChanged: allowed ? (s) => set('mode', s.first.name) : null,
          ),
          if (rec.failing) Padding(padding: const EdgeInsets.only(top: 10), child: Text(rec.error ?? 'N\'enregistre pas', style: const TextStyle(color: Palette.warn, fontSize: 13))),
          if (rec.mode != RecordMode.off) ...[
            SwitchListTile(contentPadding: EdgeInsets.zero, title: const Text('Image HD'), subtitle: const Text('Sinon le flux fluide, bien plus léger'), value: rec.hd, onChanged: allowed ? (v) => set('quality', v ? 'main' : 'sub') : null),
            SwitchListTile(contentPadding: EdgeInsets.zero, title: const Text('Avec le son'), value: rec.audio, onChanged: allowed ? (v) => set('audio', v) : null),
          ],
          const Divider(height: 28),
          const Text('Place réservée, pour toutes les caméras', style: TextStyle(fontWeight: FontWeight.w600)),
          const SizedBox(height: 8),
          if (place != null) ...[
            LinearProgressIndicator(value: (place.used / (place.limitGb.clamp(1, 1 << 30) * 1e9)).clamp(0, 1).toDouble(), minHeight: 6, borderRadius: BorderRadius.circular(3)),
            const SizedBox(height: 6),
            Text('${place.summary} · ${bytes(place.free)} libres sur le disque', style: const TextStyle(color: Palette.muted, fontSize: 13)),
            const SizedBox(height: 12),
            Row(children: [
              SizedBox(width: 130, child: TextField(key: const Key('limit'), controller: _size, enabled: allowed, keyboardType: TextInputType.number, decoration: const InputDecoration(labelText: 'Taille', suffixText: 'Go'))),
              const SizedBox(width: 12),
              FilledButton(onPressed: allowed ? _resize : null, child: const Text('Appliquer')),
            ]),
            if (place.error != null) Padding(padding: const EdgeInsets.only(top: 8), child: Text(place.error!, style: const TextStyle(color: Palette.warn, fontSize: 13))),
            if (mine case (final size, final folder))
              Padding(
                padding: const EdgeInsets.only(top: 8),
                child: TextButton(onPressed: allowed ? () => _erase(size, folder) : null, child: Text('Effacer les vidéos de cette caméra (${bytes(size)})', style: const TextStyle(color: Palette.crit))),
              ),
          ],
          if (_error != null) Padding(padding: const EdgeInsets.only(top: 10), child: Text(_error!, style: const TextStyle(color: Palette.warn))),
          if (!client.can(Perm.settings)) const Padding(padding: EdgeInsets.only(top: 10), child: Text('Ton compte ne peut pas changer ces réglages.', style: TextStyle(color: Palette.faint, fontSize: 13))),
        ]),
      ),
    );
  }
}

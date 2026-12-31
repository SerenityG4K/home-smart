/// Commandes marche/arrêt : la valeur demandée s'affiche tout de suite, et reste jusqu'à ce que
/// l'appareil la confirme (sinon la tuile clignoterait entre la demande et la réponse). Garde-fous :
/// confirmation avant d'allumer si l'appareil la demande, et avant de couper la prise qui alimente
/// le PC du serveur.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../api/client.dart';
import '../api/ha.dart';
import '../api/models.dart';
import 'common.dart';
import 'ha_page.dart';

class PowerDesk extends ChangeNotifier {
  PowerDesk(this.client) {
    client.addListener(_settle);
  }
  final HomeSmartClient client;

  /// (appareil, sortie) → valeur demandée ; la sortie est vide pour un appareil d'intégration.
  final Map<(String, String), bool> _asked = {};

  /// Sans confirmation de l'appareil au bout de ce temps, son état réel reprend.
  final Map<(String, String), Timer> _expiry = {};
  static const _patience = Duration(seconds: 4);

  @override
  void dispose() {
    client.removeListener(_settle);
    for (final t in _expiry.values) {
      t.cancel();
    }
    super.dispose();
  }

  bool? asked(String id, [String dp = '']) => _asked[(id, dp)];

  bool isOn(DeviceBrief d, Output o) => _asked[(d.id, o.dp)] ?? o.on;
  bool haOn(HaDevice d) => _asked[(d.id, '')] ?? d.lit;

  /// Appareil allumé (une de ses sorties au moins).
  bool lit(DeviceBrief d) => d.outputs.isEmpty ? d.on : d.outputs.any((o) => isOn(d, o));

  void _ask(Iterable<(String, String)> keys, bool on) {
    for (final k in keys) {
      _expiry.remove(k)?.cancel();
      _asked[k] = on;
    }
    notifyListeners();
  }

  void _forget(Iterable<(String, String)> keys) {
    var changed = false;
    for (final k in keys.toList()) {
      _expiry.remove(k)?.cancel();
      changed |= _asked.remove(k) != null;
    }
    if (changed) {
      notifyListeners();
    }
  }

  /// Commande partie : la valeur demandée attend sa confirmation.
  void _sent(Iterable<(String, String)> keys) {
    for (final k in keys) {
      if (_asked.containsKey(k)) {
        _expiry[k]?.cancel();
        _expiry[k] = Timer(_patience, () => _forget([k]));
      }
    }
    _settle();
  }

  bool? _real((String, String) key) {
    final (id, dp) = key;
    if (dp.isEmpty) {
      return client.haDevices.where((d) => d.id == id).firstOrNull?.lit;
    }
    return client.devices.where((d) => d.id == id).firstOrNull?.outputs.where((o) => o.dp == dp).firstOrNull?.on;
  }

  /// Oublie les demandes que les appareils ont confirmées.
  void _settle() => _forget([for (final k in _expiry.keys) if (_real(k) == _asked[k]) k]);

  Future<void> power(BuildContext context, DeviceBrief d, List<Output> outputs, bool on) async {
    if (!client.can(Perm.control)) {
      toast(context, 'Ton compte ne peut pas commander les appareils');
      return;
    }
    unawaited(HapticFeedback.lightImpact());
    if (on && d.confirmOn) {
      final ok = await confirm(context, title: 'Allumer « ${d.name} » ?', message: 'Cet appareil demande une confirmation avant d\'être allumé (garde-fou).', action: 'Allumer');
      if (!ok || !context.mounted) {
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
      if (!ok || !context.mounted) {
        return;
      }
    }
    final keys = [for (final o in outputs) (d.id, o.dp)];
    _ask(keys, on);
    try {
      for (final o in outputs) {
        await client.power(d.id, on, o.dp);
      }
      _sent(keys);
    } on CallError catch (e) {
      _forget(keys);
      if (context.mounted) {
        toast(context, e.message);
      }
    }
  }

  /// Appareil d'une intégration ou d'un réseau : le serveur peut répondre par une question.
  Future<void> haPower(BuildContext context, HaDevice d, bool on) async {
    unawaited(HapticFeedback.lightImpact());
    final keys = [(d.id, '')];
    // Tant que la question est posée (ou va l'être), la tuile montre l'état réel : rien n'est
    // encore allumé.
    final guarded = on ? d.confirmOn : d.confirmOff;
    Future<String?> send(bool yes) async {
      if (yes || !guarded) {
        _ask(keys, on);
      }
      final question = await client.haPower(d.id, on, confirmed: yes);
      if (question != null) {
        _forget(keys);
      }
      return question;
    }

    if (await haAsk(context, client, send)) {
      _sent(keys);
    } else {
      _forget(keys);
    }
  }

  Future<void> set(BuildContext context, DeviceBrief d, Map<String, Object?> dps) async {
    if (!client.can(Perm.control)) {
      toast(context, 'Ton compte ne peut pas commander les appareils');
      return;
    }
    try {
      await client.setDps(d.id, dps);
    } on CallError catch (e) {
      if (context.mounted) {
        toast(context, e.message);
      }
    }
  }
}

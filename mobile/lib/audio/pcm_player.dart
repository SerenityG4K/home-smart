/// Lecture du son des caméras (PCM 16 bits mono) par un petit canal natif : AudioTrack (Android),
/// AVAudioEngine (iOS). Ailleurs (version Windows de mise au point) : indisponible.
library;

import 'dart:async';

import 'package:flutter/services.dart';

class PcmPlayer {
  static const _channel = MethodChannel('homesmart/pcm');

  int? _rate;
  bool _available = true;

  bool get available => _available;

  /// Joue un morceau (démarre ou redémarre la sortie si la fréquence change). `false` : pas de
  /// sortie son sur cette plateforme.
  Future<bool> play(int rate, Uint8List pcm) async {
    if (!_available) {
      return false;
    }
    try {
      if (_rate != rate) {
        await _channel.invokeMethod<void>('start', {'rate': rate});
        _rate = rate;
      }
      await _channel.invokeMethod<void>('write', pcm);
      return true;
    } on MissingPluginException {
      _available = false;
      return false;
    } on PlatformException {
      _rate = null;
      return false;
    }
  }

  Future<void> stop() async {
    _rate = null;
    if (!_available) {
      return;
    }
    try {
      await _channel.invokeMethod<void>('stop');
    } on MissingPluginException {
      _available = false;
    } on PlatformException {
      // Déjà arrêtée.
    }
  }
}

/// Couleurs et thème : la palette sombre du client de bureau (`src/gui/theme.rs`).
library;

import 'package:flutter/foundation.dart' show kIsWeb;
import 'package:material_ui/material_ui.dart';

abstract final class Palette {
  static const bg = Color(0xFF0D1014);
  static const nav = Color(0xFF12161C);
  static const surface = Color(0xFF181D24);
  static const surfaceHi = Color(0xFF1C222B);
  static const raised = Color(0xFF212833);
  static const raisedHi = Color(0xFF2B3340);
  static const line = Color(0xFF262D38);
  static const text = Color(0xFFEEF2F6);
  static const muted = Color(0xFFA8B2C0);
  static const faint = Color(0xFF8791A0);
  static const accent = Color(0xFF22B8B0);
  static const onAccent = Color(0xFF04201E);
  static const sun = Color(0xFFFFC145);
  static const warn = Color(0xFFFF8A3D);
  static const crit = Color(0xFFFF5C6C);
}

ThemeData buildTheme() {
  final scheme = const ColorScheme.dark(
    primary: Palette.accent,
    onPrimary: Palette.onAccent,
    secondary: Palette.accent,
    onSecondary: Palette.onAccent,
    surface: Palette.surface,
    onSurface: Palette.text,
    error: Palette.crit,
    onError: Palette.bg,
    outline: Palette.line,
    surfaceContainerHighest: Palette.raised,
  );
  return ThemeData(
    colorScheme: scheme,
    scaffoldBackgroundColor: Palette.bg,
    useMaterial3: true,
    fontFamily: kIsWeb ? 'Roboto' : null,
    fontFamilyFallback: kIsWeb ? const ['Symboles', 'Emoji'] : null,
    appBarTheme: const AppBarTheme(backgroundColor: Palette.bg, foregroundColor: Palette.text, elevation: 0, scrolledUnderElevation: 0, centerTitle: false),
    cardTheme: CardThemeData(
      color: Palette.surface,
      elevation: 0,
      margin: EdgeInsets.zero,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(18), side: const BorderSide(color: Palette.line)),
    ),
    navigationBarTheme: NavigationBarThemeData(
      backgroundColor: Palette.nav,
      indicatorColor: Palette.accent.withValues(alpha: 0.18),
      iconTheme: WidgetStateProperty.resolveWith((s) => IconThemeData(color: s.contains(WidgetState.selected) ? Palette.accent : Palette.muted)),
      labelTextStyle: WidgetStateProperty.resolveWith(
        (s) => TextStyle(fontSize: 12, color: s.contains(WidgetState.selected) ? Palette.accent : Palette.muted, fontWeight: s.contains(WidgetState.selected) ? FontWeight.w600 : FontWeight.w400),
      ),
    ),
    inputDecorationTheme: InputDecorationTheme(
      filled: true,
      fillColor: Palette.surface,
      border: OutlineInputBorder(borderRadius: BorderRadius.circular(12), borderSide: const BorderSide(color: Palette.line)),
      enabledBorder: OutlineInputBorder(borderRadius: BorderRadius.circular(12), borderSide: const BorderSide(color: Palette.line)),
      focusedBorder: OutlineInputBorder(borderRadius: BorderRadius.circular(12), borderSide: const BorderSide(color: Palette.accent, width: 1.5)),
      labelStyle: const TextStyle(color: Palette.muted),
    ),
    switchTheme: SwitchThemeData(
      thumbColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? Palette.onAccent : Palette.muted),
      trackColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? Palette.accent : Palette.raised),
      trackOutlineColor: WidgetStateProperty.all(Colors.transparent),
    ),
    snackBarTheme: const SnackBarThemeData(backgroundColor: Palette.raisedHi, contentTextStyle: TextStyle(color: Palette.text), behavior: SnackBarBehavior.floating),
    // Sans ça, la piste prend la couleur du remplissage : toute barre paraît pleine.
    progressIndicatorTheme: const ProgressIndicatorThemeData(color: Palette.accent, linearTrackColor: Palette.raisedHi),
    dividerTheme: const DividerThemeData(color: Palette.line, space: 1),
  );
}

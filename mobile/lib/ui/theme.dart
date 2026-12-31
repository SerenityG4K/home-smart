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
  static const off = Color(0xFF8B95A4);

  /// Tuile d'un appareil allumé, et ce qui s'y lit ; encre sur la couleur soleil.
  static const tileOn = Color(0xFFF7F5F0);
  static const tileInk = Color(0xFF15181D);
  static const tileInk2 = Color(0xFF5F6672);
  static const sunInk = Color(0xFF11151B);
}

const _buttonText = TextStyle(fontSize: 15, fontWeight: FontWeight.w600, letterSpacing: 0.1);
final _buttonShape = RoundedRectangleBorder(borderRadius: BorderRadius.circular(14));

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
    // L'ondulation simple : celle d'origine passe par un effet graphique que les petits téléphones
    // et les navigateurs préparent au premier appui, avec un à-coup.
    splashFactory: InkRipple.splashFactory,
    // Android et iPhone gardent les leurs (retour d'un glissement du doigt compris).
    pageTransitionsTheme: PageTransitionsTheme(builders: {
      ...const PageTransitionsTheme().builders,
      TargetPlatform.windows: const FadeForwardsPageTransitionsBuilder(backgroundColor: Palette.bg),
      TargetPlatform.linux: const FadeForwardsPageTransitionsBuilder(backgroundColor: Palette.bg),
    }),
    fontFamily: kIsWeb ? 'Roboto' : null,
    fontFamilyFallback: kIsWeb ? const ['Symboles', 'Emoji'] : null,
    appBarTheme: const AppBarTheme(backgroundColor: Palette.bg, foregroundColor: Palette.text, elevation: 0, scrolledUnderElevation: 0, centerTitle: false, titleTextStyle: TextStyle(color: Palette.text, fontSize: 21, fontWeight: FontWeight.w700)),
    cardTheme: CardThemeData(
      color: Palette.surface,
      elevation: 0,
      margin: EdgeInsets.zero,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(20), side: const BorderSide(color: Palette.line)),
      clipBehavior: Clip.antiAlias,
    ),
    filledButtonTheme: FilledButtonThemeData(style: FilledButton.styleFrom(shape: _buttonShape, textStyle: _buttonText, minimumSize: const Size(64, 46))),
    outlinedButtonTheme: OutlinedButtonThemeData(style: OutlinedButton.styleFrom(shape: _buttonShape, textStyle: _buttonText, side: const BorderSide(color: Palette.line), minimumSize: const Size(64, 46))),
    textButtonTheme: TextButtonThemeData(style: TextButton.styleFrom(shape: _buttonShape, textStyle: _buttonText)),
    chipTheme: ChipThemeData(
      backgroundColor: Palette.raised,
      selectedColor: Palette.accent.withValues(alpha: 0.22),
      side: BorderSide.none,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
      labelStyle: const TextStyle(color: Palette.text, fontSize: 14, fontWeight: FontWeight.w500),
      checkmarkColor: Palette.accent,
    ),
    segmentedButtonTheme: SegmentedButtonThemeData(
      style: ButtonStyle(
        backgroundColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.selected) ? Palette.raisedHi : Palette.surface),
        foregroundColor: WidgetStateProperty.resolveWith((s) => s.contains(WidgetState.disabled) ? Palette.faint : s.contains(WidgetState.selected) ? Palette.text : Palette.muted),
        side: WidgetStateProperty.all(const BorderSide(color: Palette.line)),
        shape: WidgetStateProperty.all(_buttonShape),
        textStyle: WidgetStateProperty.all(_buttonText),
      ),
    ),
    bottomSheetTheme: const BottomSheetThemeData(
      backgroundColor: Palette.surface,
      surfaceTintColor: Colors.transparent,
      dragHandleColor: Palette.raisedHi,
      constraints: BoxConstraints(maxWidth: 560),
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.vertical(top: Radius.circular(26))),
    ),
    dialogTheme: DialogThemeData(backgroundColor: Palette.surface, shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(24))),
    sliderTheme: const SliderThemeData(activeTrackColor: Palette.accent, thumbColor: Palette.accent, inactiveTrackColor: Palette.raisedHi, padding: EdgeInsets.symmetric(horizontal: 4, vertical: 12)),
    listTileTheme: const ListTileThemeData(iconColor: Palette.muted),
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
    snackBarTheme: SnackBarThemeData(
      backgroundColor: Palette.raisedHi,
      contentTextStyle: const TextStyle(color: Palette.text),
      behavior: SnackBarBehavior.floating,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(14)),
    ),
    // Sans ça, la piste prend la couleur du remplissage : toute barre paraît pleine.
    progressIndicatorTheme: const ProgressIndicatorThemeData(color: Palette.accent, linearTrackColor: Palette.raisedHi),
    dividerTheme: const DividerThemeData(color: Palette.line, space: 1),
  );
}

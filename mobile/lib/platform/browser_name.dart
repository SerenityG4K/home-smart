/// Appareil et navigateur, tels qu'ils se présentent : nom montré au journal et dans les sessions.
library;

/// « iPhone », « Android », « Firefox, Linux ».
String browserLabel(String agent, int touchPoints) {
  if (agent.contains('iPhone')) {
    return 'iPhone';
  }
  // Un iPad se présente comme un Mac, mais avec un écran tactile.
  if (agent.contains('iPad') || (agent.contains('Macintosh') && touchPoints > 1)) {
    return 'iPad';
  }
  final browser = switch (agent) {
    _ when agent.contains('Firefox/') => 'Firefox',
    _ when agent.contains('Edg') => 'Edge',
    _ when agent.contains('OPR/') => 'Opera',
    _ when agent.contains('SamsungBrowser/') => 'Samsung Internet',
    _ when agent.contains('Chrome/') => 'Chrome',
    _ when agent.contains('Safari/') => 'Safari',
    _ => '',
  };
  final system = switch (agent) {
    _ when agent.contains('Android') => 'Android',
    _ when agent.contains('Windows') => 'Windows',
    _ when agent.contains('Macintosh') => 'Mac',
    _ when agent.contains('CrOS') => 'ChromeOS',
    _ when agent.contains('Linux') => 'Linux',
    _ => '',
  };
  final parts = [browser, system].where((p) => p.isNotEmpty);
  return parts.isEmpty ? 'navigateur' : parts.join(', ');
}

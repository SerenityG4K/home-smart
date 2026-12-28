{{flutter_js}}
{{flutter_build_config}}

(() => {
  const start = document.getElementById('start');
  const failed = (e) => {
    console.error(e);
    start.querySelector('p').textContent = "L'app ne s'est pas ouverte. Recharge la page ; si ça continue, mets à jour ton navigateur.";
  };
  // Tout vient du serveur HomeSmart, rien de Google : moteur de dessin et polices compris.
  const config = { canvasKitBaseUrl: 'canvaskit/', canvasKitVariant: 'full', fontFallbackBaseUrl: 'polices/' };
  _flutter.loader
    .load({
      config,
      onEntrypointLoaded: async (engine) => {
        const app = await engine.initializeEngine(config);
        await app.runApp();
        start.remove();
      },
    })
    .catch(failed);
})();

import AVFoundation
import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    return super.application(application, didFinishLaunchingWithOptions: launchOptions)
  }

  func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
    GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
    if let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "HomeSmartPcm") {
      PcmPlugin.register(with: registrar)
    }
  }
}

/// Son des caméras : PCM 16 bits mono, à la fréquence donnée par le serveur (canal « homesmart/pcm »).
class PcmPlugin: NSObject, FlutterPlugin {
  private let engine = AVAudioEngine()
  private let player = AVAudioPlayerNode()
  private var format: AVAudioFormat?
  /// Morceaux en attente de lecture : au-delà, le direct prendrait du retard et on jette.
  private var queued = 0

  static func register(with registrar: FlutterPluginRegistrar) {
    let channel = FlutterMethodChannel(name: "homesmart/pcm", binaryMessenger: registrar.messenger())
    let instance = PcmPlugin()
    instance.engine.attach(instance.player)
    registrar.addMethodCallDelegate(instance, channel: channel)
  }

  func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    switch call.method {
    case "start":
      let rate = ((call.arguments as? [String: Any])?["rate"] as? NSNumber)?.doubleValue ?? 16000
      stop()
      guard let f = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: rate, channels: 1, interleaved: false) else {
        result(FlutterError(code: "format", message: "format audio refusé", details: nil))
        return
      }
      do {
        try AVAudioSession.sharedInstance().setCategory(.playback, mode: .default, options: [.mixWithOthers])
        try AVAudioSession.sharedInstance().setActive(true)
        engine.connect(player, to: engine.mainMixerNode, format: f)
        try engine.start()
        player.play()
        format = f
        result(nil)
      } catch {
        result(FlutterError(code: "audio", message: error.localizedDescription, details: nil))
      }
    case "write":
      guard let data = (call.arguments as? FlutterStandardTypedData)?.data, let f = format, queued < 8 else {
        result(nil)
        return
      }
      let frames = data.count / 2
      guard frames > 0, let buffer = AVAudioPCMBuffer(pcmFormat: f, frameCapacity: AVAudioFrameCount(frames)) else {
        result(nil)
        return
      }
      buffer.frameLength = AVAudioFrameCount(frames)
      data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
        let src = raw.bindMemory(to: Int16.self)
        let dst = buffer.floatChannelData![0]
        for i in 0..<frames {
          dst[i] = Float(Int16(littleEndian: src[i])) / 32768.0
        }
      }
      queued += 1
      player.scheduleBuffer(buffer) { [weak self] in
        DispatchQueue.main.async { self?.queued -= 1 }
      }
      result(nil)
    case "stop":
      stop()
      result(nil)
    default:
      result(FlutterMethodNotImplemented)
    }
  }

  private func stop() {
    player.stop()
    if engine.isRunning {
      engine.stop()
    }
    engine.disconnectNodeOutput(player)
    format = nil
    queued = 0
  }
}

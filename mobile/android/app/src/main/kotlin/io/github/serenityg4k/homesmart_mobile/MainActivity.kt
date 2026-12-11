package io.github.serenityg4k.homesmart_mobile

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private var track: AudioTrack? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // Son des caméras : PCM 16 bits mono, à la fréquence donnée par le serveur.
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "homesmart/pcm").setMethodCallHandler { call, result ->
            when (call.method) {
                "start" -> {
                    val rate = call.argument<Int>("rate") ?: 16000
                    stopTrack()
                    val min = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)
                    // Une demi-seconde de marge : le réseau arrive par à-coups.
                    val size = maxOf(min, rate)
                    track = AudioTrack.Builder()
                        .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
                        .setAudioFormat(AudioFormat.Builder().setSampleRate(rate).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                        .setBufferSizeInBytes(size)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build()
                        .also { it.play() }
                    result.success(null)
                }
                "write" -> {
                    val bytes = call.arguments as? ByteArray
                    // Sans attendre : un morceau qui ne rentre plus est perdu (le direct ne prend pas de retard).
                    if (bytes != null) track?.write(bytes, 0, bytes.size, AudioTrack.WRITE_NON_BLOCKING)
                    result.success(null)
                }
                "stop" -> {
                    stopTrack()
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
    }

    private fun stopTrack() {
        track?.let {
            try {
                it.pause()
                it.flush()
                it.release()
            } catch (_: IllegalStateException) {
            }
        }
        track = null
    }

    override fun onDestroy() {
        stopTrack()
        super.onDestroy()
    }
}

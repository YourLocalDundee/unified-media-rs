package dev.minijoe.unified.video

import androidx.media3.common.C
import androidx.media3.common.audio.AudioProcessor
import androidx.media3.common.audio.BaseAudioProcessor
import androidx.media3.common.util.UnstableApi
import org.json.JSONObject
import java.nio.ByteBuffer
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.log10
import kotlin.math.pow
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * The player's sound tools (equalizer, volume boost, balance and the rest) for the app's own player.
 * In a browser the page does this with Web Audio, which cannot reach this player's sound; the order
 * and the numbers here are the same as there (`player_tools.rs` in um-web).
 */
@UnstableApi
class SoundTools : BaseAudioProcessor() {

    /** What the page asked for. Read by the player's thread, replaced whole by the main one. */
    class Settings(
        val bands: DoubleArray = DoubleArray(FREQUENCIES.size),
        val gain: Double = 1.0,
        val pan: Double = 0.0,
        val compressor: Boolean = false,
        val normalizer: Boolean = false,
        /** Quieter than this is shut off; 0 for no gate. */
        val gate: Double = 0.0,
        val karaoke: Boolean = false,
    ) {
        val plain = bands.all { it == 0.0 } && gain == 1.0 && pan == 0.0 &&
            !compressor && !normalizer && gate == 0.0 && !karaoke

        companion object {
            fun read(json: String): Settings {
                val o = JSONObject(json)
                val eq = o.optJSONArray("eq")
                return Settings(
                    DoubleArray(FREQUENCIES.size) { eq?.optDouble(it, 0.0) ?: 0.0 },
                    o.optDouble("gain", 1.0),
                    o.optDouble("pan", 0.0),
                    o.optBoolean("compressor"),
                    o.optBoolean("normalizer"),
                    o.optDouble("gate", 0.0),
                    o.optBoolean("karaoke"),
                )
            }
        }
    }

    @Volatile
    var settings = Settings()

    private var made: Settings? = null
    private var filters: List<Filter> = emptyList()
    private var envelope = 0.0
    private var power = 0.0
    private var level = 1.0

    override fun onConfigure(input: AudioProcessor.AudioFormat): AudioProcessor.AudioFormat {
        if (input.encoding != C.ENCODING_PCM_16BIT) {
            throw AudioProcessor.UnhandledAudioFormatException(input)
        }
        return input
    }

    override fun onFlush(streamMetadata: AudioProcessor.StreamMetadata) {
        made = null
    }

    override fun queueInput(input: ByteBuffer) {
        // The pipeline asks with its one shared empty buffer, which cannot be put into itself.
        if (!input.hasRemaining()) return
        val out = replaceOutputBuffer(input.remaining())
        val want = settings
        if (want.plain) {
            out.put(input)
        } else {
            if (made !== want) prepare(want)
            work(want, input, out)
        }
        out.flip()
    }

    private fun prepare(s: Settings) {
        val rate = inputAudioFormat.sampleRate.toDouble()
        val old = filters
        filters = FREQUENCIES.indices
            .filter { s.bands[it] != 0.0 && FREQUENCIES[it] < rate / 2 }
            .map { band ->
                // Moving a slider must not click, so a band keeps what it has in it.
                val memory = old.find { it.band == band && it.memory.size == inputAudioFormat.channelCount * 2 }?.memory
                Filter(band, s.bands[band], rate, memory ?: DoubleArray(inputAudioFormat.channelCount * 2))
            }
        if (made == null) {
            envelope = 0.0
            power = 0.0
            level = s.gain
        }
        made = s
    }

    private fun work(s: Settings, input: ByteBuffer, out: ByteBuffer) {
        val channels = inputAudioFormat.channelCount
        val rate = inputAudioFormat.sampleRate.toDouble()
        val attack = exp(-1 / (0.003 * rate))
        val release = exp(-1 / (0.25 * rate))
        val slow = exp(-1 / (0.1 * rate))
        val left = if (s.pan > 0) 1 - s.pan else 1.0
        val right = if (s.pan < 0) 1 + s.pan else 1.0
        val frame = DoubleArray(channels)
        while (input.remaining() >= channels * 2) {
            var peak = 0.0
            var sum = 0.0
            for (c in 0 until channels) {
                var x = input.short / 32768.0
                for (f in filters) x = f.run(x, c)
                frame[c] = x
                peak = maxOf(peak, abs(x))
            }
            if (s.compressor) {
                envelope = peak + (if (peak > envelope) attack else release) * (envelope - peak)
                val turn = 10.0.pow((MAKEUP - reduction(20 * log10(maxOf(envelope, 1e-6)))) / 20)
                for (c in 0 until channels) frame[c] *= turn
            }
            for (x in frame) sum += x * x
            power = sum / channels + slow * (power - sum / channels)
            val loud = sqrt(power)
            val aim = when {
                s.normalizer -> if (loud > 1e-4) (0.2 / loud).coerceIn(0.5, 3.0) else level
                s.gate > 0 && loud < s.gate -> 0.01
                else -> s.gain
            }
            level = aim + slow * (level - aim)
            if (s.karaoke) {
                if (channels == 2) {
                    val sides = frame[0] - frame[1]
                    frame[0] = sides
                    frame[1] = sides
                } else if (channels > 2) {
                    // Voices have a speaker of their own.
                    frame[2] = 0.0
                }
            }
            for (c in 0 until channels) {
                val side = when {
                    channels == 1 || c == 2 || c == 3 -> 1.0
                    c % 2 == 0 -> left
                    else -> right
                }
                out.putShort((frame[c] * level * side * 32768).coerceIn(-32768.0, 32767.0).toInt().toShort())
            }
        }
    }

    /** One band: a peak or a dip around its frequency, one octave or so wide. */
    private class Filter(val band: Int, gain: Double, rate: Double, val memory: DoubleArray) {
        private val b0: Double
        private val b1: Double
        private val b2: Double
        private val a2: Double

        init {
            val w = 2 * PI * FREQUENCIES[band] / rate
            val a = 10.0.pow(gain / 40)
            val alpha = sin(w) / 2
            val a0 = 1 + alpha / a
            b0 = (1 + alpha * a) / a0
            b1 = -2 * cos(w) / a0
            b2 = (1 - alpha * a) / a0
            a2 = (1 - alpha / a) / a0
        }

        fun run(x: Double, channel: Int): Double {
            val m = channel * 2
            val y = b0 * x + memory[m]
            memory[m] = b1 * x - b1 * y + memory[m + 1]
            memory[m + 1] = b2 * x - a2 * y
            return y
        }
    }

    companion object {
        val FREQUENCIES = doubleArrayOf(
            60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
        )

        private const val THRESHOLD = -24.0
        private const val KNEE = 30.0
        private const val RATIO = 12.0

        /** By how many decibels a sound this loud is turned down. */
        fun reduction(db: Double): Double {
            val over = db - THRESHOLD
            val slope = 1 - 1 / RATIO
            return when {
                over <= 0 -> 0.0
                over < KNEE -> slope * over * over / (2 * KNEE)
                else -> slope * (over - KNEE / 2)
            }
        }

        /** What Web Audio's compressor turns everything up by afterwards. */
        private val MAKEUP = 0.6 * reduction(0.0)
    }
}

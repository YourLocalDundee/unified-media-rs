package dev.minijoe.unified.video

import androidx.media3.common.C
import androidx.media3.common.audio.AudioProcessor
import androidx.media3.common.audio.AudioProcessor.AudioFormat
import androidx.media3.common.audio.AudioProcessor.StreamMetadata
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.log10
import kotlin.math.sin
import kotlin.math.sqrt

class SoundToolsTest {
    /** Two seconds of a tone at [level] per channel through [settings]; the level of each at the end, in dB. */
    private fun play(settings: SoundTools.Settings, hz: Double, vararg level: Double): List<Double> {
        val tools = SoundTools()
        tools.settings = settings
        tools.configure(AudioFormat(RATE, level.size, C.ENCODING_PCM_16BIT))
        tools.flush(StreamMetadata.DEFAULT)
        val sums = DoubleArray(level.size)
        for (block in 0 until 100) {
            val size = RATE / 50
            val buffer = ByteBuffer.allocateDirect(size * level.size * 2).order(ByteOrder.nativeOrder())
            for (i in 0 until size) {
                val x = sin(2 * PI * hz * (block * size + i) / RATE)
                level.forEach { buffer.putShort((x * it * 32767).toInt().toShort()) }
            }
            buffer.flip()
            tools.queueInput(buffer)
            assertEquals("all of it is taken", 0, buffer.remaining())
            val out = tools.output
            assertEquals(size * level.size * 2, out.remaining())
            if (block >= 75) {
                while (out.hasRemaining()) for (c in level.indices) {
                    val y = out.short / 32767.0
                    sums[c] += y * y
                }
            }
        }
        return sums.map { 20 * log10(sqrt(it / (25 * RATE / 50)) * sqrt(2.0) + 1e-9) }
    }

    private fun bands(at: Double, gain: Double) =
        DoubleArray(10) { if (SoundTools.FREQUENCIES[it] == at) gain else 0.0 }

    private fun near(want: Double, got: Double, by: Double = 0.3) = assertEquals(want, got, by)

    @Test
    fun nothingSetLeavesTheSoundAsItIs() {
        val tools = SoundTools()
        tools.configure(AudioFormat(RATE, 2, C.ENCODING_PCM_16BIT))
        tools.flush(StreamMetadata.DEFAULT)
        val bytes = ByteArray(400) { (it * 37).toByte() }
        tools.queueInput(AudioProcessor.EMPTY_BUFFER)
        tools.queueInput(ByteBuffer.wrap(bytes).order(ByteOrder.nativeOrder()))
        assertArrayEquals(bytes, ByteArray(400).also { tools.output.get(it) })
    }

    @Test
    fun aBandChangesItsOwnPitchAndNotOthers() {
        val up = SoundTools.Settings(bands = bands(1000.0, 6.0))
        near(-14.0, play(up, 1000.0, 0.1, 0.1)[0])
        near(-20.0, play(up, 60.0, 0.1, 0.1)[1])
    }

    @Test
    fun gainAndBalance() {
        val (left, right) = play(SoundTools.Settings(gain = 2.0, pan = 1.0), 440.0, 0.1, 0.1)
        near(-14.0, right)
        assertTrue("left is silent: $left", left < -80)
    }

    @Test
    fun theNormalizerBringsQuietAndLoudTogether() {
        val s = SoundTools.Settings(normalizer = true)
        val quiet = play(s, 440.0, 0.15, 0.15)[0]
        val loud = play(s, 440.0, 0.5, 0.5)[0]
        near(quiet, loud, 0.5)
    }

    @Test
    fun theGateShutsOffWhatIsQuiet() {
        val s = SoundTools.Settings(gate = 0.05)
        assertTrue(play(s, 440.0, 0.02, 0.02)[0] < -60)
        near(-6.0, play(s, 440.0, 0.5, 0.5)[0])
    }

    @Test
    fun theCompressorNarrowsTheDistance() {
        val s = SoundTools.Settings(compressor = true)
        val apart = play(s, 440.0, 0.9, 0.9)[0] - play(s, 440.0, 0.03, 0.03)[0]
        assertTrue("was 29.5 dB, is $apart", apart < 24)
    }

    @Test
    fun karaokeTakesOutWhatIsInTheMiddle() {
        val s = SoundTools.Settings(karaoke = true)
        assertTrue(play(s, 440.0, 0.3, 0.3)[0] < -80)
        near(-20.0, play(s, 440.0, 0.1, 0.0)[1])
        val six = play(s, 440.0, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1)
        assertTrue(six[2] < -80)
        near(-20.0, six[4])
    }

    private companion object {
        const val RATE = 48000
    }
}

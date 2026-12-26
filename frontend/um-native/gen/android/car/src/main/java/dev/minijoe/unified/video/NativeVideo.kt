package dev.minijoe.unified.video

import android.graphics.Color
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.SurfaceView
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.webkit.CookieManager
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.ui.AspectRatioFrameLayout
import dev.minijoe.unified.car.api.UnifiedApi
import io.github.anilbeesetti.nextlib.media3ext.ffdecoder.NextRenderersFactory
import org.json.JSONObject

/**
 * Plays a file as it is stored, behind the page, for the site's own player controls.
 *
 * The WebView cannot decode AC3, EAC3 or DTS sound, nor switch between a file's sound tracks, so
 * the server had to convert those for it. This player can: what the device has no decoder for is
 * decoded by the FFmpeg build that comes with nextlib. The page's half is um-web's `native.js`,
 * which calls these methods and gets [report] back.
 *
 * Every method is called on the main thread.
 */
@UnstableApi
class NativeVideo(private val web: WebView) {

    private val main = Handler(Looper.getMainLooper())
    private var player: ExoPlayer? = null
    private var frame: AspectRatioFrameLayout? = null
    private var track = 0
    private var trackChosen = false
    private var wantsPlay = false

    /** The last jump, play or pause the page asked for, so it can tell which reports came before it. */
    private var seq = 0

    private val tick = object : Runnable {
        override fun run() {
            report()
            main.postDelayed(this, TICK_MS)
        }
    }

    /** [path] on the site the page came from; anything but one of its films is refused. */
    fun open(path: String, audioTrack: Int) {
        close()
        val page = Uri.parse(web.url ?: return)
        if (!path.startsWith(STREAMS)) return
        val url = "${page.scheme}://${page.encodedAuthority}$path"
        track = audioTrack
        trackChosen = false
        wantsPlay = false
        seq = 0

        val source = OkHttpDataSource.Factory(UnifiedApi.client)
        // CookieBridge adds the session for the real site only; this is for a test copy of it.
        if (!url.startsWith(UnifiedApi.ORIGIN + "/")) {
            CookieManager.getInstance().getCookie(url)?.let {
                source.setDefaultRequestProperties(mapOf("Cookie" to it))
            }
        }
        val renderers = NextRenderersFactory(web.context)
            // The device's own decoders first, FFmpeg for what it has none for.
            .setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            .setEnableDecoderFallback(true)
        val exo = ExoPlayer.Builder(web.context, renderers)
            .setMediaSourceFactory(DefaultMediaSourceFactory(source))
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(C.USAGE_MEDIA)
                    .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                    .build(),
                true,
            )
            .setHandleAudioBecomingNoisy(true)
            .build()
        player = exo

        val surface = SurfaceView(web.context)
        val box = AspectRatioFrameLayout(web.context).apply { addView(surface, MATCH_PARENT, MATCH_PARENT) }
        frame = box
        (web.parent as ViewGroup).apply {
            setBackgroundColor(Color.BLACK)
            val at = FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, android.view.Gravity.CENTER)
            addView(box, 0, at)
        }
        web.setBackgroundColor(Color.TRANSPARENT)

        exo.setVideoSurfaceView(surface)
        exo.trackSelectionParameters = exo.trackSelectionParameters.buildUpon()
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
            .build()
        exo.addListener(listener)
        exo.setMediaItem(MediaItem.fromUri(url))
        exo.prepare()
        main.post(tick)
    }

    fun play(seq: Int) {
        this.seq = seq
        wantsPlay = true
        // Not before the right sound track is chosen, or the first moment is in the wrong one.
        if (trackChosen) player?.play()
    }

    fun pause(seq: Int) {
        this.seq = seq
        wantsPlay = false
        player?.pause()
        web.keepScreenOn = false
    }

    /** The app left the screen. */
    fun stop() {
        wantsPlay = false
        player?.pause()
    }

    fun seek(seconds: Double, seq: Int) {
        this.seq = seq
        player?.seekTo((seconds * 1000).toLong())
    }

    fun rate(rate: Float) {
        if (rate > 0) player?.setPlaybackSpeed(rate)
    }

    fun volume(volume: Float) {
        player?.volume = volume.coerceIn(0f, 1f)
    }

    /** The page's `object-fit`. */
    fun fit(mode: String) {
        frame?.resizeMode = when (mode) {
            "cover" -> AspectRatioFrameLayout.RESIZE_MODE_ZOOM
            "fill" -> AspectRatioFrameLayout.RESIZE_MODE_FILL
            else -> AspectRatioFrameLayout.RESIZE_MODE_FIT
        }
    }

    fun close() {
        main.removeCallbacks(tick)
        player?.release()
        player = null
        frame?.let { (it.parent as? ViewGroup)?.removeView(it) }
        frame = null
        web.keepScreenOn = false
    }

    private val listener = object : Player.Listener {
        override fun onTracksChanged(tracks: Tracks) {
            val exo = player ?: return
            if (trackChosen || tracks.isEmpty) return
            trackChosen = true
            // In the order the file has them, which is how the server counts them.
            tracks.groups.filter { it.type == C.TRACK_TYPE_AUDIO }.getOrNull(track)?.let {
                exo.trackSelectionParameters = exo.trackSelectionParameters.buildUpon()
                    .setOverrideForType(TrackSelectionOverride(it.mediaTrackGroup, 0))
                    .build()
            }
            if (wantsPlay) exo.play()
        }

        override fun onVideoSizeChanged(size: androidx.media3.common.VideoSize) {
            if (size.height > 0) {
                frame?.setAspectRatio(size.width * size.pixelWidthHeightRatio / size.height)
            }
        }

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            web.keepScreenOn = isPlaying
        }

        override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
            if (trackChosen) wantsPlay = playWhenReady
        }

        override fun onPlayerError(error: PlaybackException) = report(error)

        override fun onEvents(player: Player, events: Player.Events) = report()
    }

    private fun report(error: PlaybackException? = null) {
        val exo = player ?: return
        // A picture or a sound the device and FFmpeg both lack is not an error to the player: it
        // leaves that one out. To the viewer it is, and the page then asks for a converted one.
        val missing = trackChosen && listOf(C.TRACK_TYPE_VIDEO, C.TRACK_TYPE_AUDIO).any {
            exo.currentTracks.containsType(it) && !exo.currentTracks.isTypeSupported(it)
        }
        val duration = exo.duration.takeIf { it != C.TIME_UNSET } ?: 0
        val message = JSONObject()
            .put("seq", seq)
            .put("t", exo.currentPosition / 1000.0)
            .put("d", duration / 1000.0)
            .put("b", exo.bufferedPosition / 1000.0)
            .put("w", exo.videoSize.width)
            .put("h", exo.videoSize.height)
            .put("state", exo.playbackState)
            .put("playing", exo.isPlaying)
            .put("want", wantsPlay)
            .put("ended", exo.playbackState == Player.STATE_ENDED)
        if (error != null) message.put("error", error.errorCodeName)
        else if (missing) message.put("error", "no decoder")
        web.evaluateJavascript("window.umNativeEvent&&umNativeEvent($message)", null)
    }

    private companion object {
        const val STREAMS = "/api/media/stream/"
        const val TICK_MS = 250L
    }
}

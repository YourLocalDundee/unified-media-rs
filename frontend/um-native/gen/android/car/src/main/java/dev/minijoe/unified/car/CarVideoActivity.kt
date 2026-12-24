package dev.minijoe.unified.car

import android.content.ComponentName
import android.os.Bundle
import android.view.View
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.media3.common.MediaItem as ExoMediaItem
import androidx.media3.common.util.UnstableApi
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import androidx.media3.ui.PlayerView
import com.google.common.util.concurrent.MoreExecutors
import dev.minijoe.unified.car.api.ApiResult
import dev.minijoe.unified.car.api.CookieBridge
import dev.minijoe.unified.car.api.UnifiedApi
import dev.minijoe.unified.car.api.msToTicks
import dev.minijoe.unified.car.api.ticksToMs
import dev.minijoe.unified.car.playback.MediaSourceFactory
import dev.minijoe.unified.car.playback.PlaybackService
import java.util.concurrent.Executors

/**
 * Track B: video on the car's screen while parked.
 *
 * Not known to appear in a car. Android Auto documents games as the only parked apps
 * it supports, and on a real head unit (2026-08-31) its launcher did not list this
 * screen. See the note on appCategory in this module's manifest.
 *
 * It binds to [PlaybackService]'s existing session rather than owning a player, so
 * when Android Auto kills this activity on vehicle motion the audio keeps going
 * instead of the stream dying.
 */
@UnstableApi
class CarVideoActivity : AppCompatActivity() {

    private lateinit var playerView: PlayerView
    private lateinit var status: TextView
    private var controller: MediaController? = null
    private val io = Executors.newSingleThreadExecutor()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_car_video)
        playerView = findViewById(R.id.player_view)
        status = findViewById(R.id.status)
    }

    override fun onStart() {
        super.onStart()
        val token = SessionToken(this, ComponentName(this, PlaybackService::class.java))
        val future = MediaController.Builder(this, token).buildAsync()
        future.addListener({
            controller = future.get().also { c ->
                playerView.player = c
                // Something may already be playing -- the user parked mid-episode and
                // the audio surface has been running. Attach, do not restart.
                if (c.currentMediaItem == null) resolveEntryPoint(c)
            }
        }, MoreExecutors.directExecutor())
    }

    /**
     * Android Auto tears this activity down the moment the vehicle moves. That is
     * the platform's motion gate and the only thing enforcing it -- the activity
     * cannot read vehicle speed without `androidx.car.app`, and taking that
     * dependency would reclassify the app as a Car App Library app and void the
     * unknown-sources sideload path entirely.
     *
     * So the design is: let the platform kill the video surface, and make that
     * transition graceful rather than fighting it. Detach the surface, keep the
     * MediaSession playing through PlaybackService so the episode continues as
     * audio, and checkpoint the position so the phone resumes in the right place.
     *
     * Park to watch, drive to keep listening. Deliberately no path here that keeps
     * video on screen once the car is moving.
     */
    override fun onStop() {
        // Detach the surface only. The player lives in PlaybackService, so audio
        // continues uninterrupted -- releasing the controller does not stop it.
        playerView.player = null
        controller?.let { c ->
            c.currentMediaItem?.let { item ->
                NowPlayingStore.save(
                    context = this,
                    mediaId = item.mediaId,
                    positionTicks = c.currentPosition.msToTicks(),
                    title = c.mediaMetadata.title?.toString(),
                )
            }
            c.release()
        }
        controller = null
        super.onStop()
    }

    override fun onDestroy() {
        io.shutdown()
        super.onDestroy()
    }

    /**
     * Where to pick up, in descending order of precision:
     *  1. Local handoff state -- exact, instant, survives being signed out.
     *  2. The server's Continue Watching -- authoritative but up to one 10s
     *     checkpoint stale, and needs a session.
     *  3. Nothing: a cold start with no history. Say so rather than showing black.
     */
    private fun resolveEntryPoint(c: MediaController) {
        NowPlayingStore.read(this)?.takeIf { it.isFresh() }?.let { local ->
            play(c, local.mediaId, local.positionTicks, local.title)
            return
        }
        showStatus("Loading…")
        io.execute {
            val first = (UnifiedApi.resume() as? ApiResult.Ok)?.value?.firstOrNull()
            runOnUiThread {
                if (first == null) {
                    showStatus(
                        if (CookieBridge.isSignedIn())
                            "Nothing to resume. Start something on your phone."
                        else
                            getString(R.string.car_signed_out)
                    )
                } else {
                    play(c, first.id, first.positionTicks, first.displayTitle)
                }
            }
        }
    }

    /**
     * Cap chosen from the surface this activity is actually on, not a constant. On
     * the common 800x480 head unit that is 480, not 720, which roughly halves the
     * cellular cost for pixels the screen could not have shown anyway.
     */
    private fun maxHeightForThisScreen(): Int {
        val h = resources.displayMetrics.heightPixels.takeIf { it > 0 }
            ?: return MediaSourceFactory.CAR_MAX_HEIGHT
        return MediaSourceFactory.capForDisplay(h)
    }

    private fun play(c: MediaController, mediaId: String, positionTicks: Long, title: String?) {
        hideStatus()
        val item = ExoMediaItem.Builder()
            .setMediaId(mediaId)
            .setUri(UnifiedApi.hlsUrl(mediaId, maxHeight = maxHeightForThisScreen()))
            .build()
        c.setMediaItem(item, positionTicks.ticksToMs())
        c.prepare()
        c.play()
        title?.let { this.title = it }
    }

    private fun showStatus(text: String) {
        status.text = text
        status.visibility = View.VISIBLE
    }

    private fun hideStatus() { status.visibility = View.GONE }
}

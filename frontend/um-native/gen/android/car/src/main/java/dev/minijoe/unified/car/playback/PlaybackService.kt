package dev.minijoe.unified.car.playback

import android.os.Handler
import android.os.Looper
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem as ExoMediaItem
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaSession
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import dev.minijoe.unified.car.CarVideoActivity
import dev.minijoe.unified.car.api.UnifiedApi
import dev.minijoe.unified.car.api.msToTicks
import java.util.concurrent.Executors

/**
 * Track A: the audio surface Android Auto has supported all along.
 *
 * This is also the piece that survives everything else. Android Auto kills a parked
 * app the moment the car moves, so when [CarVideoActivity] dies the session here
 * keeps playing -- video becomes audio rather than silence. Park to watch, drive to
 * keep listening.
 */
@UnstableApi
class PlaybackService : MediaLibraryService() {

    private lateinit var player: ExoPlayer
    private lateinit var session: MediaLibrarySession

    private val io = Executors.newFixedThreadPool(2)
    private val main = Handler(Looper.getMainLooper())

    /** Mirrors the web player: checkpoint every 10s while playing, and on stop. */
    private val checkpoint = object : Runnable {
        override fun run() {
            reportProgress()
            main.postDelayed(this, CHECKPOINT_MS)
        }
    }

    override fun onCreate() {
        super.onCreate()
        player = ExoPlayer.Builder(this)
            // Without audio attributes carrying handleAudioFocus=true the app never
            // requests audio focus, and Android Auto will not route its audio to the
            // car speakers -- playback appears to run with no sound. This is the fix
            // for exactly that symptom, observed on a real head unit.
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
                    .setUsage(C.USAGE_MEDIA)
                    .build(),
                /* handleAudioFocus = */ true,
            )
            // Keep the network up while playing with the screen off, which is the
            // normal state for a car audio session.
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .setHandleAudioBecomingNoisy(true)
            // Use our own source factory, so segment requests carry the session cookie
            // and the transcode-not-ready 503 is retried rather than surfaced as a
            // playback error. Without this ExoPlayer builds sources with its stock
            // HTTP stack and neither behaviour applies.
            .setMediaSourceFactory(MediaSourceFactory.exoSourceFactory())
            .build().apply {
            addListener(object : Player.Listener {
                override fun onIsPlayingChanged(isPlaying: Boolean) {
                    main.removeCallbacks(checkpoint)
                    if (isPlaying) main.postDelayed(checkpoint, CHECKPOINT_MS) else reportProgress()
                }
            })
        }
        session = MediaLibrarySession.Builder(this, player, LibraryCallback()).build()
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo) = session

    override fun onDestroy() {
        reportProgress()
        main.removeCallbacks(checkpoint)
        session.release()
        player.release()
        io.shutdown()
        super.onDestroy()
    }

    /**
     * Writes the current position back so the phone resumes where the car left off.
     * Must be read on the main thread and posted from a worker -- ExoPlayer state is
     * main-thread-only, and the HTTP call must not run there.
     */
    private fun reportProgress() {
        val id = player.currentMediaItem?.mediaId ?: return
        val positionMs = player.currentPosition
        if (positionMs <= 0) return
        val ended = player.playbackState == Player.STATE_ENDED
        io.execute { UnifiedApi.postProgress(id, positionMs.msToTicks(), played = ended) }
    }

    private inner class LibraryCallback : MediaLibrarySession.Callback {

        override fun onGetLibraryRoot(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ExoMediaItem>> = Futures.immediateFuture(
            LibraryResult.ofItem(BrowseTree.rootNode(), params)
        )

        override fun onGetChildren(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            parentId: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<ExoMediaItem>>> = io.submitList {
            BrowseTree.children(parentId)
        }

        override fun onSearch(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<Void>> {
            io.execute {
                val hits = BrowseTree.search(query)
                main.post { session.notifySearchResultChanged(browser, query, hits.size, params) }
            }
            return Futures.immediateFuture(LibraryResult.ofVoid())
        }

        override fun onGetSearchResult(
            session: MediaLibrarySession,
            browser: MediaSession.ControllerInfo,
            query: String,
            page: Int,
            pageSize: Int,
            params: LibraryParams?,
        ): ListenableFuture<LibraryResult<ImmutableList<ExoMediaItem>>> = io.submitList {
            BrowseTree.search(query)
        }

        /**
         * Pin the start position instead of letting the player choose one.
         *
         * The server's HLS playlist grows as the linear transcode runs, and a
         * player that treats it as live starts at the live edge -- which is however
         * far the transcode happens to have got, not the start of the episode. The
         * manifest declares EVENT so that should not happen; this does not rely on it.
         */
        override fun onSetMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<ExoMediaItem>,
            startIndex: Int,
            startPositionMs: Long,
        ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> {
            val resolved = mediaItems.map { it.withPlaybackUri() }.toMutableList()
            val index = if (startIndex == C.INDEX_UNSET) 0 else startIndex
            val position = if (startPositionMs == C.TIME_UNSET) 0L else startPositionMs
            return Futures.immediateFuture(
                MediaSession.MediaItemsWithStartPosition(resolved, index, position)
            )
        }

        override fun onAddMediaItems(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: MutableList<ExoMediaItem>,
        ): ListenableFuture<MutableList<ExoMediaItem>> {
            return Futures.immediateFuture(mediaItems.map { it.withPlaybackUri() }.toMutableList())
        }

        /**
         * Browse rows carry a bare id; the player needs a real URI. [CarVideoActivity]
         * sends one capped to its screen, which is kept. Any app can connect to this
         * service, so an address that is not this site's stream is not.
         */
        private fun ExoMediaItem.withPlaybackUri(): ExoMediaItem {
            val uri = localConfiguration?.uri?.toString()
            if (uri != null && uri.startsWith(UnifiedApi.HLS_PREFIX)) return this
            return buildUpon()
                .setUri(UnifiedApi.hlsUrl(mediaId, maxHeight = MediaSourceFactory.CAR_MAX_HEIGHT))
                .build()
        }
    }

    /** Runs [work] off the main thread and wraps it as a library result. */
    private fun java.util.concurrent.ExecutorService.submitList(
        work: () -> List<ExoMediaItem>,
    ): ListenableFuture<LibraryResult<ImmutableList<ExoMediaItem>>> {
        val future = com.google.common.util.concurrent.SettableFuture
            .create<LibraryResult<ImmutableList<ExoMediaItem>>>()
        execute {
            val result = runCatching { ImmutableList.copyOf(work()) }
                .fold(
                    onSuccess = { LibraryResult.ofItemList(it, null) },
                    // An empty node beats an error dialog on a car screen.
                    onFailure = { LibraryResult.ofItemList(ImmutableList.of(), null) },
                )
            future.set(result)
        }
        return future
    }

    private companion object { const val CHECKPOINT_MS = 10_000L }
}

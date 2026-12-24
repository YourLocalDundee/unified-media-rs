package dev.minijoe.unified.car.playback

import android.net.Uri
import androidx.media3.common.MediaMetadata
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.exoplayer.upstream.LoadErrorHandlingPolicy
import dev.minijoe.unified.car.api.MediaItem
import dev.minijoe.unified.car.api.UnifiedApi
import dev.minijoe.unified.car.api.ticksToMs
import okhttp3.Interceptor
import okhttp3.Response

/** How the car's player fetches the server's HLS streams, and what it shows about them. */
@UnstableApi
object MediaSourceFactory {

    /** The heights the old server could cap a stream to. See [UncappedFallback] for this one. */
    private val ALLOWED_HEIGHTS = intArrayOf(360, 480, 720, 1080)

    /** For when there is no screen to measure: the audio service has none of its own. */
    const val CAR_MAX_HEIGHT = 720

    /**
     * The smallest cap that still fills [displayHeight]. Head units are commonly 800x480, where
     * 720 costs about twice the data of 480 for detail the screen cannot show.
     */
    fun capForDisplay(displayHeight: Int): Int =
        ALLOWED_HEIGHTS.firstOrNull { it >= displayHeight } ?: ALLOWED_HEIGHTS.last()

    /** Set this on `ExoPlayer.Builder`; the default has neither the session nor the retries. */
    fun exoSourceFactory(): DefaultMediaSourceFactory =
        DefaultMediaSourceFactory(
            OkHttpDataSource.Factory(
                UnifiedApi.client.newBuilder().addInterceptor(UncappedFallback).build()
            )
        )
            .setLoadErrorHandlingPolicy(TranscodeAwareErrorPolicy())

    fun metadata(item: MediaItem): MediaMetadata = MediaMetadata.Builder()
        .setTitle(item.displayTitle)
        .setSubtitle(item.overview?.take(120))
        .setArtworkUri(item.posterUrl?.let { Uri.parse(it) })
        .setIsBrowsable(false)
        .setIsPlayable(true)
        .setDurationMs(item.runtimeTicks?.ticksToMs())
        .build()
}

/**
 * Plays the full-size stream when the server does not know the height cap.
 *
 * um-media answers 404 for a capped stream (`a0h720`): `HlsRequest::parse` takes only `a0`. The old
 * server had the cap, so it is still asked for first and will be used if um-media gains it. The
 * response carries the address that answered, which is what the segments are resolved against.
 */
private object UncappedFallback : Interceptor {

    private val CAP = Regex("(/a\\d+)h\\d+(/master\\.m3u8)$")

    override fun intercept(chain: Interceptor.Chain): Response {
        val response = chain.proceed(chain.request())
        val path = response.request.url.encodedPath
        if (response.code != 404 || !CAP.containsMatchIn(path)) return response
        response.close()
        val uncapped = response.request.url.newBuilder()
            .encodedPath(CAP.replace(path, "$1$2"))
            .build()
        return chain.proceed(chain.request().newBuilder().url(uncapped).build())
    }
}

/**
 * The transcode writes segments in order. Asked for one it has not reached, the server waits about
 * ten seconds and answers 503, which means "not ready yet". The default policy gives up after a
 * few of those, and seeking forward would then stop playback; this keeps asking.
 *
 * um-media marks that answer with `X-Transcode-Status` and `Retry-After: 5`, but um-api does not
 * pass either on, so a 503 for a segment is taken to mean it.
 */
@UnstableApi
internal class TranscodeAwareErrorPolicy : DefaultLoadErrorHandlingPolicy() {

    override fun getRetryDelayMsFor(info: LoadErrorHandlingPolicy.LoadErrorInfo): Long {
        val e = info.exception
        val notReady = e is HttpDataSource.InvalidResponseCodeException &&
            e.responseCode == 503 &&
            e.dataSpec.uri.path?.endsWith(".ts") == true
        // Bounded, or a transcode that died would leave the player waiting forever.
        return if (notReady && info.errorCount <= MAX_NOT_READY_RETRIES) RETRY_AFTER_MS
        else super.getRetryDelayMsFor(info)
    }

    private companion object {
        const val RETRY_AFTER_MS = 5_000L
        const val MAX_NOT_READY_RETRIES = 60
    }
}

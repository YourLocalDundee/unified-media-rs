package dev.minijoe.unified.car

import android.content.Context
import androidx.core.content.edit

/**
 * Where the parked video screen was when it last closed, so it reopens there exactly
 * and also when signed out. [CarVideoActivity] writes and reads it. What was playing on
 * the phone comes from the server instead (`GET /api/media/resume`).
 */
object NowPlayingStore {

    private const val PREFS = "car_now_playing"

    fun save(context: Context, mediaId: String, positionTicks: Long, title: String?) {
        context.prefs().edit {
            putString("media_id", mediaId)
            putLong("position_ticks", positionTicks)
            putString("title", title)
            putLong("updated_at", System.currentTimeMillis())
        }
    }

    fun read(context: Context): NowPlaying? {
        val p = context.prefs()
        val id = p.getString("media_id", null) ?: return null
        return NowPlaying(
            mediaId = id,
            positionTicks = p.getLong("position_ticks", 0L),
            title = p.getString("title", null),
            updatedAt = p.getLong("updated_at", 0L),
        )
    }

    private fun Context.prefs() = getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    data class NowPlaying(
        val mediaId: String,
        val positionTicks: Long,
        val title: String?,
        val updatedAt: Long,
    ) {
        /** Old state is worse than none -- fall through to the server. */
        fun isFresh(maxAgeMs: Long = 6 * 60 * 60 * 1000L): Boolean =
            System.currentTimeMillis() - updatedAt < maxAgeMs
    }
}

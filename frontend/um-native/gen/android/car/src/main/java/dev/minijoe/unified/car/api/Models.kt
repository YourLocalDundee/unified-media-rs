package dev.minijoe.unified.car.api

import org.json.JSONArray
import org.json.JSONObject

/** 100-nanosecond units. The server stores every position and runtime this way. */
const val TICKS_PER_MS = 10_000L

fun Long.ticksToMs(): Long = this / TICKS_PER_MS
fun Long.msToTicks(): Long = this * TICKS_PER_MS

/** A library row, as `um_models::MediaItem` is sent. */
data class MediaItem(
    val id: String,
    val type: String,
    val title: String,
    val year: Int?,
    val overview: String?,
    val runtimeTicks: Long?,
    val seasonNumber: Int?,
    val episodeNumber: Int?,
    val episodeTitle: String?,
    val posterPath: String?,
    /** Only `/resume` sends it. */
    val positionTicks: Long,
) {
    val isSeries: Boolean get() = type == "series"

    /** A series row is only a heading for its episodes; there is no file behind it. */
    val isPlayable: Boolean get() = id.isNotEmpty() && !isSeries

    val posterUrl: String? get() = posterPath?.let { "https://image.tmdb.org/t/p/w500$it" }

    /** The one line the car shows for a row. */
    val displayTitle: String
        get() = when {
            type == "episode" && seasonNumber != null && episodeNumber != null ->
                "S%02dE%02d  %s".format(seasonNumber, episodeNumber, episodeTitle ?: title)
            year != null -> "$title ($year)"
            else -> title
        }

    companion object {
        fun from(o: JSONObject) = MediaItem(
            id = o.optStringOrNull("id").orEmpty(),
            type = o.optStringOrNull("type").orEmpty(),
            title = o.optStringOrNull("title").orEmpty(),
            year = o.optIntOrNull("year"),
            overview = o.optStringOrNull("overview"),
            runtimeTicks = o.optLongOrNull("runtime_ticks"),
            seasonNumber = o.optIntOrNull("season_number"),
            episodeNumber = o.optIntOrNull("episode_number"),
            episodeTitle = o.optStringOrNull("episode_title"),
            // An episode without art of its own borrows its show's, which `/resume` nests.
            posterPath = o.optStringOrNull("poster_path")
                ?: o.optJSONObject("series")?.optStringOrNull("poster_path"),
            positionTicks = o.optLongOrNull("positionTicks") ?: 0L,
        )

        fun listFrom(a: JSONArray): List<MediaItem> =
            (0 until a.length()).mapNotNull { i ->
                runCatching { from(a.getJSONObject(i)) }.getOrNull()
            }
    }
}

// optString hands back the text "null" for a JSON null.
private fun JSONObject.optStringOrNull(k: String): String? =
    if (isNull(k)) null else optString(k).takeIf { it.isNotBlank() }

private fun JSONObject.optIntOrNull(k: String): Int? = if (isNull(k)) null else optInt(k)

private fun JSONObject.optLongOrNull(k: String): Long? = if (isNull(k)) null else optLong(k)

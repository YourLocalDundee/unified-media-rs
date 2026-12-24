package dev.minijoe.unified.car.playback

import android.net.Uri
import androidx.media3.common.MediaItem as ExoMediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.util.UnstableApi
import dev.minijoe.unified.car.api.ApiResult
import dev.minijoe.unified.car.api.CookieBridge
import dev.minijoe.unified.car.api.MediaItem
import dev.minijoe.unified.car.api.UnifiedApi

/**
 * The tree Android Auto renders in the car's media browser: Continue Watching, Movies, TV
 * (series, seasons, episodes) and Recently Added, plus search.
 *
 * Signed out, Continue Watching is absent and the rest works: the library is public.
 */
@UnstableApi
object BrowseTree {

    const val ROOT = "__ROOT__"
    const val CONTINUE = "__CONTINUE__"
    const val MOVIES = "__MOVIES__"
    const val TV = "__TV__"
    const val RECENT = "__RECENT__"

    private const val SERIES_PREFIX = "series:"
    /** `season:<series id>/<number>`; seasons are not rows and have no id of their own. */
    private const val SEASON_PREFIX = "season:"

    fun rootNode(): ExoMediaItem = browsableNode(ROOT, "Unified Media")

    private fun rootChildren(): List<ExoMediaItem> = buildList {
        if (CookieBridge.isSignedIn()) add(browsableNode(CONTINUE, "Continue Watching"))
        add(browsableNode(MOVIES, "Movies"))
        add(browsableNode(TV, "TV"))
        add(browsableNode(RECENT, "Recently Added"))
    }

    /** Resolves one node id to its children. Does network calls: not for the main thread. */
    fun children(nodeId: String): List<ExoMediaItem> = when {
        nodeId == ROOT -> rootChildren()
        nodeId == CONTINUE -> UnifiedApi.resume().items().playable()
        nodeId == MOVIES -> UnifiedApi.movies().items().playable()
        nodeId == RECENT -> UnifiedApi.recentlyAdded().items().playable()
        nodeId == TV -> UnifiedApi.series().items().filter { it.isSeries }.map {
            browsableNode(SERIES_PREFIX + it.id, it.displayTitle, it.posterUrl)
        }

        nodeId.startsWith(SERIES_PREFIX) -> {
            val series = nodeId.removePrefix(SERIES_PREFIX)
            val seasons = UnifiedApi.episodes(series).items().groupBy { it.seasonNumber }
            // One season is not worth a level of browsing in a car: show its episodes.
            seasons.values.singleOrNull()?.playable() ?: seasons.map { (number, episodes) ->
                browsableNode(
                    "$SEASON_PREFIX$series/${number ?: ""}",
                    number?.let { "Season $it" } ?: episodes.first().title,
                    episodes.mapNotNull { it.posterUrl }.maxOrNull(),
                )
            }
        }

        nodeId.startsWith(SEASON_PREFIX) -> {
            val series = nodeId.removePrefix(SEASON_PREFIX).substringBeforeLast('/')
            val number = nodeId.substringAfterLast('/').toIntOrNull()
            UnifiedApi.episodes(series).items().filter { it.seasonNumber == number }.playable()
        }

        else -> emptyList()
    }

    fun search(query: String): List<ExoMediaItem> = UnifiedApi.search(query).items().playable()

    /** Signed out and failed both render as an empty node rather than an error. */
    private fun ApiResult<List<MediaItem>>.items(): List<MediaItem> =
        (this as? ApiResult.Ok)?.value.orEmpty()

    private fun List<MediaItem>.playable(): List<ExoMediaItem> = filter { it.isPlayable }.map {
        ExoMediaItem.Builder()
            .setMediaId(it.id)
            .setMediaMetadata(MediaSourceFactory.metadata(it))
            .build()
    }

    private fun browsableNode(id: String, title: String, artUrl: String? = null): ExoMediaItem =
        ExoMediaItem.Builder()
            .setMediaId(id)
            .setMediaMetadata(
                MediaMetadata.Builder()
                    .setTitle(title)
                    .setArtworkUri(artUrl?.let { Uri.parse(it) })
                    .setIsBrowsable(true)
                    .setIsPlayable(false)
                    .build()
            )
            .build()
}

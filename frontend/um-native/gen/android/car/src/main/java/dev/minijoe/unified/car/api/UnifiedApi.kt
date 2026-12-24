package dev.minijoe.unified.car.api

import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.TimeUnit

/** What a call can come back as. Having no session is not a failure. */
sealed interface ApiResult<out T> {
    data class Ok<T>(val value: T) : ApiResult<T>

    /** 401 (signed out), or 403 (the account owes a password change). Do not retry. */
    data object NeedsSession : ApiResult<Nothing>

    data class Failed(val code: Int, val reason: String) : ApiResult<Nothing>
}

/**
 * Thin client over the Unified Media HTTP API (`contracts/openapi.yaml`, `services/um-api`).
 *
 *  - No `Origin` header is ever set. The server lets a write with no `Origin` through and refuses
 *    one with an origin it does not know.
 *  - Everything here is on the public site, so it works over any mobile connection.
 */
object UnifiedApi {

    /** The site the phone screen opens (`tauri.conf.json`); the session cookie belongs to it. */
    const val ORIGIN = "https://minijoe.dev"

    private const val API = "$ORIGIN/api/media"

    private val JSON = "application/json; charset=utf-8".toMediaType()

    val client: OkHttpClient = OkHttpClient.Builder()
        .addInterceptor(CookieBridge)
        .followRedirects(false)
        .followSslRedirects(false)
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .build()

    // ---- browse -------------------------------------------------------------

    fun recentlyAdded(): ApiResult<List<MediaItem>> = items("limit=50")
    fun movies(): ApiResult<List<MediaItem>> = items("type=movie&limit=200")
    fun series(): ApiResult<List<MediaItem>> = items("type=series&limit=200")
    fun search(query: String): ApiResult<List<MediaItem>> = items("q=${urlEncode(query)}&limit=50")

    /** Public. */
    private fun items(query: String) = get("$API/items?$query") { MediaItem.listFrom(JSONArray(it)) }

    /** Signed in. Continue Watching, most recent first, each with the caller's position. */
    fun resume(): ApiResult<List<MediaItem>> =
        get("$API/resume") { MediaItem.listFrom(JSONArray(it)) }

    /**
     * Public. Every episode of a series, in order.
     *
     * The old server had a seasons route and an episodes-of-a-season route for the car. This one
     * has neither; the library page's route carries all the episodes, and `BrowseTree` groups
     * them into seasons.
     */
    fun episodes(seriesId: String): ApiResult<List<MediaItem>> =
        get("$API/items/${urlEncode(seriesId)}/page") { text ->
            val page = JSONObject(text)
            val seriesPoster = MediaItem.from(page.getJSONObject("item")).posterPath
            MediaItem.listFrom(page.getJSONArray("episodes"))
                .map { it.copy(posterPath = it.posterPath ?: seriesPoster) }
        }

    // ---- write --------------------------------------------------------------

    /** Signed in. */
    fun postProgress(mediaId: String, positionTicks: Long, played: Boolean): ApiResult<Unit> {
        val body = JSONObject()
            .put("mediaId", mediaId)
            .put("positionTicks", positionTicks)
            .apply { if (played) put("played", true) }
            .toString()
            .toRequestBody(JSON)
        return call(Request.Builder().url("$API/progress").post(body)) { }
    }

    // ---- playback -----------------------------------------------------------

    /**
     * The transcoded stream, no taller than [maxHeight] if the server can cap it. Library files
     * run about 6 Mbps, several GB an hour over a mobile connection.
     *
     * The cap is in the path (`a0h720`) because segment addresses in the playlist are relative.
     */
    fun hlsUrl(mediaId: String, maxHeight: Int): String =
        "$HLS_PREFIX${urlEncode(mediaId)}/a0h$maxHeight/master.m3u8"

    const val HLS_PREFIX = "$API/hls/"

    // ---- plumbing -----------------------------------------------------------

    private fun <T> get(url: String, parse: (String) -> T): ApiResult<T> =
        call(Request.Builder().url(url)) { parse(it.body?.string().orEmpty()) }

    private fun <T> call(request: Request.Builder, read: (Response) -> T): ApiResult<T> =
        runCatching {
            client.newCall(request.header("Accept", "application/json").build()).execute().use {
                when {
                    it.code == 401 || it.code == 403 -> ApiResult.NeedsSession
                    !it.isSuccessful -> ApiResult.Failed(it.code, it.message)
                    else -> ApiResult.Ok(read(it))
                }
            }
        }.getOrElse { ApiResult.Failed(-1, it.message ?: "network error") }

    private fun urlEncode(s: String): String =
        java.net.URLEncoder.encode(s, "UTF-8").replace("+", "%20")
}

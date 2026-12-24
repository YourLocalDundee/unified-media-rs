package dev.minijoe.unified.car.api

import android.webkit.CookieManager
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.Interceptor
import okhttp3.Response

/**
 * Shares the session cookie with the app's WebView.
 *
 * The phone screen loads the live site, so once the user signs in there the session cookie is in
 * the app's WebView cookie store. The car reuses it rather than having a second login.
 *
 * No session is a normal state: the browse tree then leaves out Continue Watching.
 *
 * It has to work in both directions. The server replaces a session's id once a day and names the
 * new one in `Set-Cookie`; the old id stops working a minute later. A request from the car can be
 * the one that triggers that, so the answer is stored in the WebView as a browser would. If it
 * were dropped, using the car would sign the phone out.
 */
object CookieBridge : Interceptor {

    private const val SESSION_COOKIE = "unified-session"
    private val site = UnifiedApi.ORIGIN.toHttpUrl()

    fun isSignedIn(): Boolean =
        cookies()?.split(';')?.any { it.trim().startsWith("$SESSION_COOKIE=") } == true

    private fun cookies(): String? = runCatching {
        CookieManager.getInstance().getCookie(UnifiedApi.ORIGIN)?.takeIf { it.isNotBlank() }
    }.getOrNull()

    override fun intercept(chain: Interceptor.Chain): Response {
        val request = chain.request()
        // The session goes to the site and nowhere else.
        if (request.url.host != site.host || request.url.scheme != site.scheme) {
            return chain.proceed(request)
        }
        val cookies = cookies()
        val response = chain.proceed(
            if (cookies == null) request
            else request.newBuilder().header("Cookie", cookies).build()
        )
        val changed = response.headers("Set-Cookie")
        if (changed.isNotEmpty()) runCatching {
            val store = CookieManager.getInstance()
            changed.forEach { store.setCookie(UnifiedApi.ORIGIN, it) }
            store.flush()
        }
        return response
    }
}

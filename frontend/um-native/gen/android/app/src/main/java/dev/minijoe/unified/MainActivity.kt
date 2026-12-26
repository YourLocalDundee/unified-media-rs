package dev.minijoe.unified

import android.os.Bundle
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.util.UnstableApi
import dev.minijoe.unified.video.NativeVideo

@androidx.annotation.OptIn(UnstableApi::class)
class MainActivity : TauriActivity() {
  private var web: WebView? = null
  private var video: NativeVideo? = null

  // The page's full screen is only the app's bars being hidden, so Back has to end it here.
  private val leaveFullscreen = object : OnBackPressedCallback(false) {
    override fun handleOnBackPressed() {
      web?.evaluateJavascript("document.exitFullscreen()", null)
    }
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
  }

  // A page that goes full screen in a WebView only fills the WebView; the status and navigation
  // bars stay over it. The site says when that happens (`tell_shell` in um-web's player.rs).
  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    web = webView
    video = NativeVideo(webView)
    onBackPressedDispatcher.addCallback(this, leaveFullscreen)
    webView.addJavascriptInterface(Shell(), "UnifiedShell")
  }

  override fun onStop() {
    // Off the screen: stop, as the page's own video does.
    video?.stop()
    super.onStop()
  }

  override fun onDestroy() {
    video?.close()
    super.onDestroy()
  }

  inner class Shell {
    @JavascriptInterface
    fun setFullscreen(on: Boolean) = runOnUiThread {
      val bars = WindowCompat.getInsetsController(window, window.decorView)
      bars.systemBarsBehavior =
        WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
      leaveFullscreen.isEnabled = on
      if (on) {
        bars.hide(WindowInsetsCompat.Type.systemBars())
      } else {
        bars.show(WindowInsetsCompat.Type.systemBars())
      }
    }

    // The app's own player, for the formats a page cannot play. Called by the site's native.js.
    @JavascriptInterface
    fun nativeOpen(path: String, audioTrack: Int) = runOnUiThread { video?.open(path, audioTrack) }

    @JavascriptInterface
    fun nativePlay(seq: Int) = runOnUiThread { video?.play(seq) }

    @JavascriptInterface
    fun nativePause(seq: Int) = runOnUiThread { video?.pause(seq) }

    @JavascriptInterface
    fun nativeSeek(seconds: Double, seq: Int) = runOnUiThread { video?.seek(seconds, seq) }

    @JavascriptInterface
    fun nativeRate(rate: Double) = runOnUiThread { video?.rate(rate.toFloat()) }

    @JavascriptInterface
    fun nativeVolume(volume: Double) = runOnUiThread { video?.volume(volume.toFloat()) }

    @JavascriptInterface
    fun nativeFit(mode: String) = runOnUiThread { video?.fit(mode) }

    @JavascriptInterface
    fun nativeLook(json: String) = runOnUiThread { video?.look(json) }

    @JavascriptInterface
    fun nativeSound(json: String) = runOnUiThread { video?.sound(json) }

    @JavascriptInterface
    fun nativeClose() = runOnUiThread { video?.close() }
  }
}

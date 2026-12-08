package com.freelove.player

import android.content.pm.PackageManager
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.view.KeyEvent
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat

class MainActivity : TauriActivity() {
  private val television by lazy {
    (resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK) == Configuration.UI_MODE_TYPE_TELEVISION ||
      packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    if (!television && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      window.isNavigationBarContrastEnforced = false
    }
    if (television) {
      WindowCompat.getInsetsController(window, window.decorView).apply {
        systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        hide(WindowInsetsCompat.Type.systemBars())
      }
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    if (television) {
      webView.settings.userAgentString += " HGhubTV"
      webView.requestFocus()
    } else {
      ViewCompat.setOnApplyWindowInsetsListener(webView) { view, insets ->
        val bottom = mobileDockInset(insets, view.resources.displayMetrics.density.toDouble())
        webView.evaluateJavascript(
          "if (document.documentElement) document.documentElement.style.setProperty('--mobile-dock-inset', '${bottom}px')",
          null,
        )
        ViewCompat.onApplyWindowInsets(view, insets)
      }
      ViewCompat.requestApplyInsets(webView)
    }
  }

  override fun onStart() {
    super.onStart()
    if (!television) BackgroundPlayback.enterForeground(this)
  }

  override fun onStop() {
    if (!television) BackgroundPlayback.leaveForeground(this)
    super.onStop()
  }

  override fun dispatchKeyEvent(event: KeyEvent): Boolean {
    if (television && currentFocus is WebView && event.keyCode == KeyEvent.KEYCODE_DPAD_CENTER) {
      // Treat the remote's select button like Enter for HTML controls.
      return super.dispatchKeyEvent(KeyEvent(
        event.downTime, event.eventTime, event.action, KeyEvent.KEYCODE_ENTER,
        event.repeatCount, event.metaState, event.deviceId, 0, event.flags, event.source
      ))
    }
    return super.dispatchKeyEvent(event)
  }
}

package com.freelove.player

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.annotation.Keep
import androidx.core.content.ContextCompat
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import app.tauri.annotation.InvokeArg
import app.tauri.plugin.JSObject

@Keep @InvokeArg
class BackgroundPlaybackArgs {
  lateinit var sessionId: String
  var version: Long = 0
  lateinit var url: String
  lateinit var format: String
  lateinit var title: String
  var positionSec: Double = 0.0
  var rate: Double = 1.0
  var paused: Boolean = true
  var volume: Double = 1.0
  var activate: Boolean = false
  var stamp: Long = 0

  fun matches(id: String, version: Long) = sessionId == id && this.version == version
}

@Keep @InvokeArg
class BackgroundPlaybackKey {
  lateinit var sessionId: String
  var version: Long = 0
  var stamp: Long = 0
}

internal object BackgroundPlayback {
  private var foreground = true
  private var latestStamp = 0L
  private var prepared: BackgroundPlaybackArgs? = null
  private var starting: BackgroundPlaybackArgs? = null
  private var stopped: Pair<BackgroundPlaybackArgs, JSObject>? = null
  var service: BackgroundPlaybackService? = null

  fun stage(context: Context, args: BackgroundPlaybackArgs) {
    if (args.stamp < latestStamp) return
    latestStamp = args.stamp
    prepared = args
    if (args.activate && !foreground) activate(context)
  }

  fun enterForeground(context: Context) {
    foreground = true
    service?.stopPlayback(false, null)
    if (starting != null) {
      starting = null
      context.stopService(Intent(context, BackgroundPlaybackService::class.java))
    }
  }

  fun leaveForeground(context: Context) {
    foreground = false
    activate(context)
  }

  private fun activate(context: Context) {
    val args = prepared ?: return
    if (!args.activate || args.paused || service?.matches(args.sessionId, args.version) == true ||
      starting?.matches(args.sessionId, args.version) == true) return
    starting = args
    try {
      ContextCompat.startForegroundService(context, Intent(context, BackgroundPlaybackService::class.java))
    } catch (_: IllegalStateException) {
      starting = null
      stopped = args to snapshot(args, args.positionSec, args.rate, true, false, "无法启动系统后台播放")
    }
  }

  fun takeStart(): BackgroundPlaybackArgs? {
    val input = starting
    starting = null
    val latest = prepared ?: return null
    return input?.takeIf { !foreground && latest.activate && latest.matches(it.sessionId, it.version) && !latest.paused }
      ?.let { latest }
  }

  fun finish(context: Context, key: BackgroundPlaybackKey): JSObject? {
    latestStamp = maxOf(latestStamp, key.stamp)
    if (prepared?.let { it.matches(key.sessionId, key.version) && it.stamp <= key.stamp } == true) prepared = null
    if (starting?.let { it.matches(key.sessionId, key.version) && it.stamp <= key.stamp } == true) {
      starting = null
      context.stopService(Intent(context, BackgroundPlaybackService::class.java))
    }
    val active = service
    if (active?.matches(key.sessionId, key.version) == true) return active.finish(key.stamp)
    val previous = stopped
    if (previous?.first?.let { it.matches(key.sessionId, key.version) && it.stamp <= key.stamp } == true) {
      stopped = null
      return previous.second
    }
    return null
  }

  fun remember(args: BackgroundPlaybackArgs, result: JSObject) {
    stopped = args to result
    if (prepared?.matches(args.sessionId, args.version) == true) prepared = null
  }

  fun snapshot(args: BackgroundPlaybackArgs, position: Double, rate: Double, paused: Boolean, stopped: Boolean, error: String?): JSObject {
    return JSObject().apply {
      put("sessionId", args.sessionId)
      put("version", args.version)
      put("positionSec", position)
      put("rate", rate)
      put("paused", paused)
      put("stopped", stopped)
      put("error", error)
    }
  }
}

class BackgroundPlaybackService : MediaSessionService() {
  private lateinit var player: ExoPlayer
  private lateinit var session: MediaSession
  private var playing: BackgroundPlaybackArgs? = null

  override fun onCreate() {
    super.onCreate()
    player = ExoPlayer.Builder(this).build()
    player.setAudioAttributes(AudioAttributes.Builder()
      .setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).build(), true)
    player.setHandleAudioBecomingNoisy(true)
    player.trackSelectionParameters = player.trackSelectionParameters.buildUpon()
      .setTrackTypeDisabled(C.TRACK_TYPE_VIDEO, true).build()
    val openApp = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java),
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
    session = MediaSession.Builder(this, player).setSessionActivity(openApp).build()
    BackgroundPlayback.service = this
    player.addListener(object : Player.Listener {
      override fun onPlayerError(error: PlaybackException) {
        stopPlayback(false, "后台播放读取媒体失败")
      }
      override fun onPlaybackStateChanged(state: Int) {
        if (state == Player.STATE_IDLE || state == Player.STATE_ENDED) stopPlayback(true, null)
      }
    })
  }

  override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession = session

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val args = BackgroundPlayback.takeStart()
    if (args != null) {
      val item = MediaItem.Builder().setMediaId(args.sessionId).setUri(args.url)
        .setMediaMetadata(MediaMetadata.Builder().setTitle(args.title).build())
      if (args.format == "hls") item.setMimeType(MimeTypes.APPLICATION_M3U8)
      if (args.format == "dash") item.setMimeType(MimeTypes.APPLICATION_MPD)
      playing = args
      player.setMediaItem(item.build(), (args.positionSec * 1000).toLong())
      player.setPlaybackSpeed(args.rate.toFloat())
      player.volume = args.volume.toFloat()
      player.prepare()
      player.play()
    } else if (playing == null) {
      stopSelf(startId)
    }
    super.onStartCommand(intent, flags, startId)
    return START_NOT_STICKY
  }

  fun matches(id: String, version: Long): Boolean = playing?.matches(id, version) == true

  private fun result(args: BackgroundPlaybackArgs, stopped: Boolean, error: String?): JSObject {
    val idle = player.playbackState == Player.STATE_IDLE || player.playbackState == Player.STATE_ENDED
    return BackgroundPlayback.snapshot(args, player.currentPosition / 1000.0,
      player.playbackParameters.speed.toDouble(), idle || !player.playWhenReady || stopped || error != null, stopped, error)
  }

  fun finish(stamp: Long): JSObject? {
    val args = playing?.takeIf { it.stamp <= stamp } ?: return null
    val snapshot = result(args, false, null)
    playing = null
    player.pause()
    stopSelf()
    return snapshot
  }

  internal fun stopPlayback(stopped: Boolean, error: String?) {
    val args = playing ?: return
    BackgroundPlayback.remember(args, result(args, stopped, error))
    playing = null
    player.pause()
    stopSelf()
  }

  override fun onTaskRemoved(rootIntent: Intent?) { stopPlayback(true, null) }

  override fun onDestroy() {
    if (BackgroundPlayback.service === this) BackgroundPlayback.service = null
    session.release()
    player.release()
    super.onDestroy()
  }
}

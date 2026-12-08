package com.freelove.player

import android.Manifest
import android.app.Activity
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.activity.result.ActivityResult
import androidx.annotation.Keep
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import app.tauri.PermissionState
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.journeyapps.barcodescanner.ScanIntentResult
import com.journeyapps.barcodescanner.ScanOptions
import java.io.File
import java.math.BigInteger
import java.net.Inet4Address
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.util.ArrayDeque
import org.json.JSONArray

@Keep @InvokeArg
class RemoteServiceArgs {
  lateinit var id: String
  lateinit var network: String
  var port: Int = 0
}

@Keep @InvokeArg
class RemoteSignArgs {
  lateinit var payload: String
}

internal fun mobileDockInset(insets: WindowInsetsCompat, density: Double): Double {
  val navigation = insets.getInsets(WindowInsetsCompat.Type.navigationBars()).bottom
  val tappable = insets.getInsets(WindowInsetsCompat.Type.tappableElement()).bottom
  return if (tappable > 0) maxOf(navigation, tappable) / density + 8
    else maxOf(navigation / density + 4, 8.0)
}

@Keep
@TauriPlugin(permissions = [Permission(alias = "microphone", strings = [Manifest.permission.RECORD_AUDIO])])
class RemotePlatformPlugin(private val activity: Activity) : Plugin(activity) {
  private val handler = Handler(Looper.getMainLooper())
  private val speech = RemoteSpeech(activity)
  private val nsd get() = activity.getSystemService(NsdManager::class.java)
  private var registration: NsdManager.RegistrationListener? = null
  private var stopDiscovery: (() -> Unit)? = null
  private val keyLock = Any()

  @Command
  fun remoteStorage(invoke: Invoke) {
    invoke.resolve(JSObject().put("path", File(activity.noBackupFilesDir, "remote").absolutePath))
  }

  @Command
  fun deviceName(invoke: Invoke) {
    invoke.resolve(JSObject().put("name", Build.MODEL))
  }

  @Command
  fun dockInset(invoke: Invoke) {
    activity.runOnUiThread {
      val decor = activity.window.decorView
      val insets = ViewCompat.getRootWindowInsets(decor)
      if (insets == null) {
        invoke.resolve(JSObject().put("bottom", org.json.JSONObject.NULL))
        return@runOnUiThread
      }
      val bottom = mobileDockInset(insets, decor.resources.displayMetrics.density.toDouble())
      invoke.resolve(JSObject().put("bottom", bottom))
    }
  }

  @Command
  fun tvAddress(invoke: Invoke) {
    val mode = activity.resources.configuration.uiMode and Configuration.UI_MODE_TYPE_MASK
    val television = mode == Configuration.UI_MODE_TYPE_TELEVISION ||
        activity.packageManager.hasSystemFeature("android.software.leanback")
    if (!television) {
      invoke.reject("手机遥控服务由电视端提供。")
      return
    }
    val manager = activity.getSystemService(ConnectivityManager::class.java)
    val networks = listOfNotNull(manager.activeNetwork) + manager.allNetworks
    val endpoint = networks.asSequence().distinct().filter { network ->
      val capabilities = manager.getNetworkCapabilities(network)
      capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true ||
          capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true
    }.firstNotNullOfOrNull { network ->
      manager.getLinkProperties(network)?.linkAddresses.orEmpty().asSequence()
        .map { it.address }.filterIsInstance<Inet4Address>()
        .firstOrNull { it.isSiteLocalAddress || it.isLinkLocalAddress }
        ?.let { network to it }
    }
    if (endpoint == null) invoke.reject("请先让电视连接局域网。")
    else invoke.resolve(JSObject().put("address", endpoint.second.hostAddress)
      .put("network", endpoint.first.networkHandle.toString()))
  }

  @Command
  fun advertise(invoke: Invoke) {
    val args = invoke.parseArgs(RemoteServiceArgs::class.java)
    activity.runOnUiThread {
      releaseRegistration()
      val listener = object : NsdManager.RegistrationListener {
        override fun onServiceRegistered(info: NsdServiceInfo) { invoke.resolve(JSObject()) }
        override fun onRegistrationFailed(info: NsdServiceInfo, code: Int) {
          if (registration == this) registration = null
          invoke.reject("无法广播电视服务 ($code)。")
        }
        override fun onServiceUnregistered(info: NsdServiceInfo) {}
        override fun onUnregistrationFailed(info: NsdServiceInfo, code: Int) {}
      }
      val service = NsdServiceInfo().apply {
        serviceName = "FreeTV " + args.id.take(6)
        serviceType = SERVICE
        port = args.port
        setAttribute("id", args.id)
        setAttribute("name", Build.MODEL.take(48))
        setAttribute("v", "1")
      }
      try {
        if (Build.VERSION.SDK_INT >= 33) service.network = Network.fromNetworkHandle(args.network.toLong())
        registration = listener
        nsd.registerService(service, NsdManager.PROTOCOL_DNS_SD, listener)
      } catch (error: RuntimeException) {
        registration = null
        invoke.reject("无法广播电视服务。" + error.message.orEmpty())
      }
    }
  }

  @Command
  fun stopAdvertising(invoke: Invoke) {
    activity.runOnUiThread {
      releaseRegistration()
      invoke.resolve(JSObject())
    }
  }

  private fun releaseRegistration() {
    val registered = registration ?: return
    registration = null
    try { nsd.unregisterService(registered) } catch (_: IllegalArgumentException) {
      // Android may already have dropped a registration on network loss.
    }
  }

  @Command
  fun discover(invoke: Invoke) {
    activity.runOnUiThread {
      stopDiscovery?.invoke()
      val found = linkedMapOf<String, JSObject>()
      val queue = ArrayDeque<NsdServiceInfo>()
      val names = mutableSetOf<String>()
      var resolving: NsdManager.ResolveListener? = null
      var done = false
      lateinit var listener: NsdManager.DiscoveryListener
      val wifi = activity.applicationContext.getSystemService(WifiManager::class.java)
      val multicast = wifi?.createMulticastLock("HGhubRemote")
      fun finish(error: String? = null) {
        if (done) return
        done = true
        stopDiscovery = null
        try { nsd.stopServiceDiscovery(listener) } catch (_: IllegalArgumentException) {
          // A failed start has no listener to stop.
        }
        if (Build.VERSION.SDK_INT >= 34) {
          resolving?.let { pending ->
            try { nsd.stopServiceResolution(pending) } catch (_: IllegalArgumentException) {
              // Resolution may complete before its result is handled on the UI thread.
            }
          }
        }
        if (multicast?.isHeld == true) multicast.release()
        if (error == null) invoke.resolve(JSObject().put("devices", JSONArray(found.values)))
        else invoke.reject(error)
      }
      fun resolveNext() {
        if (done || resolving != null || queue.isEmpty()) return
        val service = queue.removeFirst()
        val request = object : NsdManager.ResolveListener {
          override fun onResolveFailed(info: NsdServiceInfo, code: Int) {
            handler.post { resolving = null; resolveNext() }
          }
          override fun onServiceResolved(info: NsdServiceInfo) {
            handler.post {
              if (!done && service.serviceName in names) {
                val id = info.attributes["id"]?.decodeToString()
                val version = info.attributes["v"]?.decodeToString()
                val host = if (Build.VERSION.SDK_INT >= 34) {
                  info.hostAddresses.firstOrNull { it is Inet4Address }?.hostAddress
                } else (info.host as? Inet4Address)?.hostAddress
                if (id != null && version == "1" && host != null && info.port > 0) {
                  found[service.serviceName] = JSObject().put("id", id)
                    .put("name", info.attributes["name"]?.decodeToString() ?: info.serviceName)
                    .put("address", host + ":" + info.port)
                }
              }
              resolving = null
              resolveNext()
            }
          }
        }
        resolving = request
        nsd.resolveService(service, request)
      }
      listener = object : NsdManager.DiscoveryListener {
        override fun onDiscoveryStarted(type: String) {}
        override fun onDiscoveryStopped(type: String) {}
        override fun onStartDiscoveryFailed(type: String, code: Int) {
          handler.post { finish("无法发现局域网电视 ($code)。") }
        }
        override fun onStopDiscoveryFailed(type: String, code: Int) {}
        override fun onServiceFound(service: NsdServiceInfo) {
          handler.post {
            if (!done && names.size < 32 && names.add(service.serviceName)) {
              queue.addLast(service)
              resolveNext()
            }
          }
        }
        override fun onServiceLost(service: NsdServiceInfo) {
          handler.post { names.remove(service.serviceName); found.remove(service.serviceName) }
        }
      }
      stopDiscovery = { finish() }
      try {
        multicast?.acquire()
        nsd.discoverServices(SERVICE, NsdManager.PROTOCOL_DNS_SD, listener)
        handler.postDelayed({ finish() }, 2500)
      } catch (_: RuntimeException) {
        finish("无法访问局域网。请检查网络与系统权限。")
      }
    }
  }

  @Command
  fun sign(invoke: Invoke) {
    try {
      val bytes = Base64.decode(invoke.parseArgs(RemoteSignArgs::class.java).payload, BASE64_FLAGS)
      val result = synchronized(keyLock) {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        if (!store.containsAlias(KEY_ALIAS)) {
          val spec = KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .build()
          KeyPairGenerator.getInstance("EC", "AndroidKeyStore").apply { initialize(spec) }.generateKeyPair()
        }
        val privateKey = store.getKey(KEY_ALIAS, null) as PrivateKey
        val point = (store.getCertificate(KEY_ALIAS).publicKey as ECPublicKey).w
        val signature = Signature.getInstance("SHA256withECDSA").apply { initSign(privateKey); update(bytes) }.sign()
        JSObject().put("public_key", encode(byteArrayOf(4) + coordinate(point.affineX) + coordinate(point.affineY)))
          .put("signature", encode(signature))
      }
      invoke.resolve(result)
    } catch (error: Exception) {
      invoke.reject("无法使用手机安装身份。" + error.message.orEmpty())
    }
  }

  @Command
  fun scanQr(invoke: Invoke) {
    activity.runOnUiThread {
      val intent = ScanOptions().setDesiredBarcodeFormats(ScanOptions.QR_CODE)
        .setBeepEnabled(false).setOrientationLocked(false).setPrompt("扫描 FreeTV 电视的遥控二维码")
        .createScanIntent(activity)
      startActivityForResult(invoke, intent, "onScanResult")
    }
  }

  @Keep @ActivityCallback
  fun onScanResult(invoke: Invoke, result: ActivityResult) {
    val link = ScanIntentResult.parseActivityResult(result.resultCode, result.data).contents
    invoke.resolve(JSObject().put("link", link))
  }

  @Command fun stageBackgroundPlayback(invoke: Invoke) = activity.runOnUiThread {
    BackgroundPlayback.stage(activity, invoke.parseArgs(BackgroundPlaybackArgs::class.java))
    invoke.resolve(JSObject())
  }

  @Command fun finishBackgroundPlayback(invoke: Invoke) = activity.runOnUiThread {
    val snapshot = BackgroundPlayback.finish(activity, invoke.parseArgs(BackgroundPlaybackKey::class.java))
    if (snapshot == null) invoke.resolve() else invoke.resolve(snapshot)
  }

  @Command fun voiceStatus(invoke: Invoke) = activity.runOnUiThread { speech.status(invoke) }
  @Command fun voicePrepare(invoke: Invoke) = activity.runOnUiThread { speech.prepare(invoke) }
  @Command fun voiceProgress(invoke: Invoke) = activity.runOnUiThread { speech.progress(invoke) }
  @Command fun voiceStop(invoke: Invoke) = activity.runOnUiThread {
    cancelMicrophoneRequest()
    speech.stop(invoke)
  }
  @Command fun voiceCancel(invoke: Invoke) = activity.runOnUiThread {
    cancelMicrophoneRequest()
    speech.cancel()
    invoke.resolve(JSObject())
  }
  @Command fun voiceSettings(invoke: Invoke) = activity.runOnUiThread { speech.settings(invoke) }

  private var microphoneRequest: Invoke? = null
  private var microphoneCanceled = false

  private fun cancelMicrophoneRequest() {
    val pending = microphoneRequest ?: return
    if (!microphoneCanceled) {
      microphoneCanceled = true
      pending.reject("已取消录音。")
    }
  }

  @Command
  fun voiceListen(invoke: Invoke) {
    activity.runOnUiThread {
      if (microphoneRequest != null) invoke.reject("正在等待麦克风授权。")
      else if (getPermissionState("microphone") == PermissionState.GRANTED) speech.listen(invoke)
      else {
        microphoneRequest = invoke
        microphoneCanceled = false
        requestPermissionForAlias("microphone", invoke, "onMicrophone")
      }
    }
  }

  @Keep @PermissionCallback
  fun onMicrophone(invoke: Invoke) {
    microphoneRequest = null
    if (microphoneCanceled) return
    if (getPermissionState("microphone") == PermissionState.GRANTED) speech.listen(invoke)
    else invoke.reject("麦克风未授权，可在系统设置中开启。")
  }

  override fun onPause(activity: AppCompatActivity) { speech.cancel() }
  override fun onDestroy(activity: AppCompatActivity) {
    cancelMicrophoneRequest()
    speech.destroy()
    stopDiscovery?.invoke()
    releaseRegistration()
  }

  companion object {
    private const val SERVICE = "_hghub-remote._tcp."
    private const val KEY_ALIAS = "hghub-remote-install-p256"
    private const val BASE64_FLAGS = Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING
    private fun encode(bytes: ByteArray): String = Base64.encodeToString(bytes, BASE64_FLAGS)
    private fun coordinate(value: BigInteger): ByteArray {
      val source = value.toByteArray()
      val size = minOf(32, source.size)
      return ByteArray(32).also { source.copyInto(it, 32 - size, source.size - size, source.size) }
    }
  }
}

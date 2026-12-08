import { existsSync, mkdirSync, copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { prepareRemoteSpeech } from "./prepare-remote-speech.mjs";

// Reapply FreeTV's Android sources and resources after android init.
const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const app = JSON.parse(readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"));
const packagePath = app.identifier.split(".");
const main = join(root, "src-tauri/gen/android/app/src/main");
const manifest = join(main, "AndroidManifest.xml");
if (existsSync(manifest)) {
  if (!process.env.TAURI_ENV_PLATFORM || process.env.TAURI_ENV_PLATFORM === "android") {
    await prepareRemoteSpeech("android");
  }
  const java = join(main, "java", ...packagePath);
  mkdirSync(java, { recursive: true });
  copyFileSync(join(root, "src-tauri/android/OrientationPlugin.kt"), join(java, "OrientationPlugin.kt"));
  copyFileSync(join(root, "src-tauri/android/LoginWebViewProfile.kt"), join(java, "LoginWebViewProfile.kt"));
  for (const name of ["MainActivity.kt", "LoginWebViewPlugin.kt", "LoginWebViewActivity.kt", "PluginDocumentsPlugin.kt", "PluginDocumentPaths.kt", "RemotePlatformPlugin.kt", "RemoteSpeech.kt", "BackgroundPlaybackService.kt"]) {
    copyFileSync(join(root, "src-tauri/android", name), join(java, name));
  }
  const test = join(main, "../androidTest");
  const testJava = join(test, "java", ...packagePath);
  mkdirSync(testJava, { recursive: true });
  copyFileSync(join(root, "src-tauri/android/tests/LoginProfileIsolationTest.kt"), join(testJava, "LoginProfileIsolationTest.kt"));
  copyFileSync(join(root, "src-tauri/android/tests/AndroidManifest.xml"), join(test, "AndroidManifest.xml"));
  copyFileSync(join(root, "src-tauri/android/tests/ProcessLoginIsolationTest.kt"), join(testJava, "ProcessLoginIsolationTest.kt"));
  const unit = join(main, "../test/java", ...packagePath);
  mkdirSync(unit, { recursive: true });
  copyFileSync(join(root, "src-tauri/android/tests/PluginDocumentPathsTest.kt"), join(unit, "PluginDocumentPathsTest.kt"));
  const debug = join(main, "../debug");
  const debugJava = join(debug, "java", ...packagePath);
  mkdirSync(debugJava, { recursive: true });
  copyFileSync(join(root, "src-tauri/android/tests/process/ProcessIsolationFixture.kt"), join(debugJava, "ProcessIsolationFixture.kt"));
  copyFileSync(join(root, "src-tauri/android/tests/process/AndroidManifest.xml"), join(debug, "AndroidManifest.xml"));
  mkdirSync(join(main, "res/xml"), { recursive: true });
  copyFileSync(join(root, "src-tauri/android/network_security_config.xml"), join(main, "res/xml/network_security_config.xml"));
  mkdirSync(join(main, "res/drawable-xhdpi"), { recursive: true });
  copyFileSync(join(root, "src-tauri/android/tv_banner.png"), join(main, "res/drawable-xhdpi/tv_banner.png"));
  let xml = readFileSync(manifest, "utf8");
  for (const permission of ["ACCESS_NETWORK_STATE", "ACCESS_WIFI_STATE", "CHANGE_WIFI_MULTICAST_STATE", "RECORD_AUDIO", "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_MEDIA_PLAYBACK", "WAKE_LOCK"]) {
    const entry = `android:name="android.permission.${permission}"`;
    if (!xml.includes(entry)) xml = xml.replace(/<application\b/, `<uses-permission ${entry} />\n    <application`);
  }
  xml = xml.replace(/\s*<intent><action android:name="android\.speech\.RecognitionService" \/><\/intent>/, "");
  xml = xml.replace(/\s*<queries>\s*<\/queries>/, "");
  const gradlePath = join(main, "../../build.gradle.kts");
  const rootGradlePath = join(main, "../../../build.gradle.kts");
  const rootGradle = readFileSync(rootGradlePath, "utf8");
  const kotlin = rootGradle.replace("org.jetbrains.kotlin:kotlin-gradle-plugin:1.9.25",
    "org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.10");
  if (kotlin !== rootGradle) writeFileSync(rootGradlePath, kotlin);
  const gradle = readFileSync(gradlePath, "utf8");
  const scanner = 'implementation("com.journeyapps:zxing-android-embedded:4.3.0")';
  const speech = 'implementation(files("libs/sherpa-onnx.aar"))';
  const media3 = ["exoplayer", "exoplayer-hls", "exoplayer-dash", "session"]
    .map(module => `implementation("androidx.media3:media3-${module}:1.11.1")`);
  const dependencies = [scanner, speech, ...media3].filter(dependency => !gradle.includes(dependency));
  if (dependencies.length) {
    writeFileSync(gradlePath, gradle.replace(/\bdependencies\s*\{/, `dependencies {\n    ${dependencies.join("\n    ")}`));
  }
  const stringsPath = join(main, "res/values/strings.xml");
  const strings = readFileSync(stringsPath, "utf8");
  const label = app.productName.replaceAll("&", "&amp;").replaceAll("<", "&lt;");
  writeFileSync(stringsPath, strings.replace(/(<string name="(?:app_name|main_activity_title)">)[^<]*(<\/string>)/g, (_, start, end) => `${start}${label}${end}`));
  if (/android:networkSecurityConfig=/.test(xml)) xml = xml.replace(/android:networkSecurityConfig="[^"]*"/, 'android:networkSecurityConfig="@xml/network_security_config"');
  else xml = xml.replace(/<application\b/, '<application android:networkSecurityConfig="@xml/network_security_config"');
  if (!xml.includes('android:name="android.hardware.touchscreen"')) {
    xml = xml.replace(/^([ \t]*)<application\b/m, '$1<uses-feature android:name="android.hardware.touchscreen" android:required="false" />\n\n$1<application');
  }
  for (const feature of ["android.hardware.camera", "android.hardware.camera.autofocus"]) {
    if (!xml.includes(`android:name="${feature}"`)) {
      xml = xml.replace(/<application\b/, `<uses-feature android:name="${feature}" android:required="false" />\n    <application`);
    }
  }
  if (!xml.includes('android:banner=')) {
    xml = xml.replace(/<application\b/, '<application android:banner="@drawable/tv_banner"');
  }
  const tvCategory = '<category android:name="android.intent.category.LEANBACK_LAUNCHER" />';
  xml = xml.replace(/<intent-filter>[\s\S]*?<\/intent-filter>/g, filter =>
    filter.includes('android.intent.category.LAUNCHER')
      ? filter.replace(/^[ \t]*(?:<!-- AndroidTV support -->\r?\n[ \t]*)?<category android:name="android.intent.category.LEANBACK_LAUNCHER" \/>\r?\n/m, "")
      : filter);
  if (!xml.includes(tvCategory)) {
    xml = xml.replace('</intent-filter>', `</intent-filter>
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                ${tvCategory}
            </intent-filter>`);
  }
  if (!xml.includes('android:name=".LoginWebViewActivity"')) {
    xml = xml.replace("</application>", '    <activity android:name=".LoginWebViewActivity" android:exported="false" android:process=":hpp_login" android:configChanges="orientation|keyboardHidden|keyboard|screenSize|screenLayout|smallestScreenSize|uiMode" android:theme="@android:style/Theme.Material.Light.NoActionBar" />\n    </application>');
  }
  if (!xml.includes('android:name=".BackgroundPlaybackService"')) {
    xml = xml.replace("</application>", `    <service android:name=".BackgroundPlaybackService" android:exported="false" android:foregroundServiceType="mediaPlayback">
            <intent-filter><action android:name="androidx.media3.session.MediaSessionService" /></intent-filter>
        </service>
    </application>`);
  }
  writeFileSync(manifest, xml);
  console.log("[android] 已同步 FreeTV 原生源码、电视启动资源和媒体回环网络配置");
}

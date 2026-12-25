# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile
# The site calls these by name (MainActivity.Shell).
-keepclassmembers class dev.minijoe.unified.MainActivity$Shell {
    @android.webkit.JavascriptInterface <methods>;
}
# Full screen: the WebView refuses it unless its client has both of these, and the second only calls
# its parent, so it was taken out as unneeded.
-keepclassmembers class dev.minijoe.unified.RustWebChromeClient {
    public void onShowCustomView(android.view.View, android.webkit.WebChromeClient$CustomViewCallback);
    public void onHideCustomView();
}

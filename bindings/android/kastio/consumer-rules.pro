# SPDX-License-Identifier: MIT OR Apache-2.0
# Native code calls these by name.
-keep class app.kastio.binding.NativeBridge { native <methods>; }
-keep interface app.kastio.binding.KastioSource$Listener { *; }
-keep class * implements app.kastio.binding.KastioSource$Listener {
    public void onState(int);
    public void onKeyframeRequest(int);
    public void onBitrate(int, int);
    public void onError(int, java.lang.String);
    public void onSelect(java.lang.String);
}

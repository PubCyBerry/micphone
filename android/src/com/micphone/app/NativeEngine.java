package com.micphone.app;

public final class NativeEngine {
    static {
        System.loadLibrary("micphone_mobile");
    }

    private NativeEngine() {}

    public static native int nativeStart(
            int ipPacked,
            int port,
            int pin,
            int powerMode,
            boolean voiceDsp
    );

    public static native void nativeStop();

    public static native void nativeSetMuted(boolean muted);

    public static native void nativeSetGainAndGate(int gainPct, int gatePeak);

    public static native long nativeReadTelemetry();

    public static native int nativeProbeHost(int ipPacked, int port, int pin, int timeoutMs);

    public static native void nativeStartDiscovery(int pin);

    public static native void nativeStopDiscovery();

    public static native long nativePollDiscovery();

    public static int packIpv4(String ipStr) {
        if (ipStr == null) return 0;
        String[] parts = ipStr.trim().split("\\.");
        if (parts.length != 4) return 0;
        try {
            int b0 = Integer.parseInt(parts[0]) & 0xFF;
            int b1 = Integer.parseInt(parts[1]) & 0xFF;
            int b2 = Integer.parseInt(parts[2]) & 0xFF;
            int b3 = Integer.parseInt(parts[3]) & 0xFF;
            return (b0 << 24) | (b1 << 16) | (b2 << 8) | b3;
        } catch (NumberFormatException e) {
            return 0;
        }
    }

    public static String unpackIpv4(int packed) {
        return ((packed >>> 24) & 0xFF) + "."
                + ((packed >>> 16) & 0xFF) + "."
                + ((packed >>> 8) & 0xFF) + "."
                + (packed & 0xFF);
    }
}

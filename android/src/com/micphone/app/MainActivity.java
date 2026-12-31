package com.micphone.app;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.ClipDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.LayerDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.provider.Settings;
import android.text.InputType;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.Window;
import android.widget.Button;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.util.Collections;

/**
 * AudioRelay-inspired ultra-lightweight native Android UI (zero AndroidX/Kotlin/Compose bloat).
 *
 * - Two tabs: [ Server / Mic ] and [ Settings ]
 * - Automatic Tailscale & LAN PC discovery + PC-initiated 1-click Auto-Connect
 * - Screen-off optimization: UI timer runs ONLY between onStart() and onStop() -> 0 UI wakeups when screen is off
 */
public final class MainActivity extends Activity {
    private static final int REQ_PERMS = 100;
    private static final String PREFS = "micphone_prefs";

    private static final int COL_BG = 0xFF0B101B;
    private static final int COL_NAV = 0xFF101726;
    private static final int COL_CARD = 0xFF141D2F;
    private static final int COL_BORDER = 0xFF26344F;
    private static final int COL_BTN = 0xFF1E2A42;
    private static final int COL_ACCENT = 0xFF10B981;
    private static final int COL_ACCENT_DARK = 0xFF065F46;
    private static final int COL_WARN = 0xFFF59E0B;
    private static final int COL_DANGER = 0xFFDC2626;
    private static final int COL_TEXT = 0xFFF1F5F9;
    private static final int COL_MUTED = 0xFF94A3B8;

    private SharedPreferences prefs;
    private final Handler uiHandler = new Handler(Looper.getMainLooper());
    private boolean uiVisible = false;

    private LinearLayout serverTabContainer;
    private LinearLayout settingsTabContainer;
    private Button tabServerBtn;
    private Button tabSettingsBtn;

    private TextView phoneIpsLabel;
    private TextView discoveredPcBanner;
    private Button connectDiscoveredBtn;
    private String discoveredIp = "";
    private int discoveredPort = 48765;

    private EditText ipInput;
    private EditText portInput;
    private EditText pinInput;

    private TextView statusBadge;
    private TextView telemetryLabel;
    private ProgressBar vuBar;
    private Button startStopBtn;
    private Button muteBtn;

    private TextView gainValLabel;
    private SeekBar gainSeek;
    private TextView gateValLabel;
    private SeekBar gateSeek;

    private Button modeEcoBtn;
    private Button modeStdBtn;
    private Button modeLowLatBtn;
    private int powerMode = 1; // 0 = Eco, 1 = Standard, 2 = Ultra-Low Latency

    private CheckBox voiceDspCheck;
    private CheckBox autoAcceptCheck;
    private Button batteryOptBtn;

    private final Runnable uiTick = new Runnable() {
        @Override
        public void run() {
            if (!uiVisible) return;
            pollDiscoveryAndTelemetry();
            uiHandler.postDelayed(this, 100);
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Window w = getWindow();
        if (w != null) {
            w.setStatusBarColor(COL_NAV);
            w.setNavigationBarColor(COL_BG);
        }

        prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        powerMode = prefs.getInt("power_mode", 1);

        buildUi();
        requestRequiredPermissions();
    }

    @Override
    protected void onStart() {
        super.onStart();
        uiVisible = true;
        refreshLocalIps();
        refreshBatteryButtonText();
        NativeEngine.nativeStartDiscovery(parsePin());
        uiHandler.removeCallbacks(uiTick);
        uiHandler.post(uiTick);
    }

    @Override
    protected void onStop() {
        // Stop UI polling completely when screen turns off or app goes to background -> 0% UI battery usage!
        uiVisible = false;
        uiHandler.removeCallbacks(uiTick);
        if (!MicService.isStreaming) {
            // Keep discovery open only while app is visible if not streaming
            NativeEngine.nativeStopDiscovery();
        }
        savePrefs();
        super.onStop();
    }

    private int dp(int v) {
        return (int) TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics());
    }

    private GradientDrawable roundBg(int fill, int stroke, int radiusDp) {
        GradientDrawable gd = new GradientDrawable();
        gd.setColor(fill);
        gd.setCornerRadius(dp(radiusDp));
        if (stroke != 0) {
            gd.setStroke(dp(1), stroke);
        }
        return gd;
    }

    private LinearLayout card() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setBackground(roundBg(COL_CARD, COL_BORDER, 14));
        int p = dp(14);
        box.setPadding(p, p, p, p);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        lp.bottomMargin = dp(12);
        box.setLayoutParams(lp);
        return box;
    }

    private TextView label(String text, float sp, int color, boolean bold) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, sp);
        tv.setTextColor(color);
        if (bold) tv.setTypeface(Typeface.DEFAULT_BOLD);
        return tv;
    }

    private Button styledBtn(String text, int fill, int border, int textColor) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(text);
        b.setTextColor(textColor);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        b.setTypeface(Typeface.DEFAULT_BOLD);
        b.setBackground(roundBg(fill, border, 10));
        b.setPadding(dp(12), dp(8), dp(12), dp(8));
        return b;
    }

    private EditText styledInput(String value, String hint, int inputType) {
        EditText et = new EditText(this);
        et.setText(value);
        et.setHint(hint);
        et.setHintTextColor(COL_MUTED);
        et.setTextColor(COL_TEXT);
        et.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        et.setInputType(inputType);
        et.setBackground(roundBg(COL_NAV, COL_BORDER, 9));
        et.setPadding(dp(12), dp(9), dp(12), dp(9));
        return et;
    }

    private void buildUi() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(COL_BG);

        // Top Bar (AudioRelay style: Title + [Server / Mic] [Settings] tabs)
        LinearLayout nav = new LinearLayout(this);
        nav.setOrientation(LinearLayout.HORIZONTAL);
        nav.setGravity(Gravity.CENTER_VERTICAL);
        nav.setBackgroundColor(COL_NAV);
        nav.setPadding(dp(16), dp(12), dp(16), dp(12));

        LinearLayout titleCol = new LinearLayout(this);
        titleCol.setOrientation(LinearLayout.VERTICAL);
        titleCol.addView(label("MicPhone", 18, COL_TEXT, true));
        titleCol.addView(label("Rust + NEON Wireless Mic", 11, COL_MUTED, false));
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        nav.addView(titleCol, titleLp);

        tabServerBtn = styledBtn("Server", COL_ACCENT_DARK, COL_ACCENT, COL_TEXT);
        tabSettingsBtn = styledBtn("Settings", COL_BTN, COL_BORDER, COL_TEXT);
        LinearLayout.LayoutParams tabLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(38));
        tabLp.leftMargin = dp(8);
        nav.addView(tabServerBtn, tabLp);
        nav.addView(tabSettingsBtn, tabLp);

        tabServerBtn.setOnClickListener(v -> switchTab(true));
        tabSettingsBtn.setOnClickListener(v -> switchTab(false));
        root.addView(nav);

        ScrollView scroll = new ScrollView(this);
        LinearLayout body = new LinearLayout(this);
        body.setOrientation(LinearLayout.VERTICAL);
        int bp = dp(14);
        body.setPadding(bp, bp, bp, dp(24));

        serverTabContainer = new LinearLayout(this);
        serverTabContainer.setOrientation(LinearLayout.VERTICAL);
        buildServerTab();
        body.addView(serverTabContainer);

        settingsTabContainer = new LinearLayout(this);
        settingsTabContainer.setOrientation(LinearLayout.VERTICAL);
        settingsTabContainer.setVisibility(View.GONE);
        buildSettingsTab();
        body.addView(settingsTabContainer);

        scroll.addView(body);
        root.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.MATCH_PARENT));
        setContentView(root);
        updatePowerModeButtons();
    }

    private void buildServerTab() {
        // 1. Phone IP Banner Card (just like AudioRelay's Server tab showing your device IPs)
        LinearLayout ipCard = card();
        ipCard.addView(label("Phone Network Status", 13, COL_MUTED, true));
        phoneIpsLabel = label("Detecting Tailscale & Wi-Fi / USB IPs...", 14, COL_ACCENT, true);
        phoneIpsLabel.setPadding(0, dp(4), 0, 0);
        ipCard.addView(phoneIpsLabel);
        serverTabContainer.addView(ipCard);

        // 2. Active Microphone Stream Card
        LinearLayout streamCard = card();
        statusBadge = label("Idle — Ready to Connect", 16, COL_TEXT, true);
        streamCard.addView(statusBadge);
        telemetryLabel = label("Open MicPhone on your PC (Tailscale, Wi-Fi, or USB)", 12, COL_MUTED, false);
        telemetryLabel.setPadding(0, dp(3), 0, dp(10));
        streamCard.addView(telemetryLabel);

        vuBar = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        vuBar.setMax(1000);
        vuBar.setProgress(0);
        GradientDrawable track = roundBg(COL_NAV, COL_BORDER, 7);
        ClipDrawable fill = new ClipDrawable(roundBg(COL_ACCENT, 0, 7), Gravity.LEFT, ClipDrawable.HORIZONTAL);
        LayerDrawable layers = new LayerDrawable(new Drawable[]{track, fill});
        layers.setId(0, android.R.id.background);
        layers.setId(1, android.R.id.progress);
        vuBar.setProgressDrawable(layers);
        LinearLayout.LayoutParams vuLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(18));
        vuLp.bottomMargin = dp(12);
        streamCard.addView(vuBar, vuLp);

        LinearLayout btnRow = new LinearLayout(this);
        btnRow.setOrientation(LinearLayout.HORIZONTAL);
        startStopBtn = styledBtn("Start Microphone", COL_ACCENT, COL_ACCENT, COL_BG);
        muteBtn = styledBtn("Mute", COL_BTN, COL_BORDER, COL_TEXT);
        muteBtn.setEnabled(false);

        LinearLayout.LayoutParams b1Lp = new LinearLayout.LayoutParams(0, dp(46), 1.6f);
        b1Lp.rightMargin = dp(8);
        LinearLayout.LayoutParams b2Lp = new LinearLayout.LayoutParams(0, dp(46), 1f);
        btnRow.addView(startStopBtn, b1Lp);
        btnRow.addView(muteBtn, b2Lp);
        streamCard.addView(btnRow);

        // Gain Slider inside Active Card
        int savedGain = prefs.getInt("gain_pct", 100);
        gainValLabel = label("Mic Volume Boost: " + savedGain + "%", 13, COL_TEXT, false);
        gainValLabel.setPadding(0, dp(12), 0, dp(2));
        streamCard.addView(gainValLabel);
        gainSeek = new SeekBar(this);
        gainSeek.setMax(275); // 25%..300%
        gainSeek.setProgress(Math.max(0, savedGain - 25));
        gainSeek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
                int pct = 25 + progress;
                gainValLabel.setText("Mic Volume Boost: " + pct + "%");
                NativeEngine.nativeSetGainAndGate(pct, currentGate());
            }
            @Override public void onStartTrackingTouch(SeekBar s) {}
            @Override public void onStopTrackingTouch(SeekBar s) { savePrefs(); }
        });
        streamCard.addView(gainSeek);
        serverTabContainer.addView(streamCard);

        // 3. Discovered PCs + Manual Connection Card (AudioRelay Player/Servers list)
        LinearLayout pcCard = card();
        pcCard.addView(label("Available Computers (Auto-Discovery)", 14, COL_TEXT, true));
        discoveredPcBanner = label("Listening for PC beacon on Tailscale / Wi-Fi / USB...", 13, COL_MUTED, false);
        discoveredPcBanner.setPadding(0, dp(6), 0, dp(8));
        pcCard.addView(discoveredPcBanner);

        connectDiscoveredBtn = styledBtn("Connect to Discovered PC", COL_ACCENT_DARK, COL_ACCENT, COL_TEXT);
        connectDiscoveredBtn.setVisibility(View.GONE);
        LinearLayout.LayoutParams discBtnLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(42));
        discBtnLp.bottomMargin = dp(12);
        pcCard.addView(connectDiscoveredBtn, discBtnLp);
        connectDiscoveredBtn.setOnClickListener(v -> {
            if (!discoveredIp.isEmpty()) {
                ipInput.setText(discoveredIp);
                portInput.setText(String.valueOf(discoveredPort));
                startStreamTo(discoveredIp, discoveredPort);
            }
        });

        pcCard.addView(label("Target PC Address (Tailscale or LAN IP)", 12, COL_MUTED, false));
        LinearLayout ipRow = new LinearLayout(this);
        ipRow.setOrientation(LinearLayout.HORIZONTAL);
        ipRow.setPadding(0, dp(6), 0, 0);

        ipInput = styledInput(prefs.getString("pc_ip", ""), "e.g. 100.64.55.106", InputType.TYPE_CLASS_PHONE);
        portInput = styledInput(String.valueOf(prefs.getInt("pc_port", 48765)), "48765", InputType.TYPE_CLASS_NUMBER);

        LinearLayout.LayoutParams ipLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 2.2f);
        ipLp.rightMargin = dp(8);
        LinearLayout.LayoutParams portLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        ipRow.addView(ipInput, ipLp);
        ipRow.addView(portInput, portLp);
        pcCard.addView(ipRow);

        serverTabContainer.addView(pcCard);

        startStopBtn.setOnClickListener(v -> {
            if (MicService.isStreaming) {
                stopStream();
            } else {
                String ip = ipInput.getText().toString().trim();
                if (ip.isEmpty() && !discoveredIp.isEmpty()) {
                    ip = discoveredIp;
                    ipInput.setText(ip);
                }
                if (NativeEngine.packIpv4(ip) == 0) {
                    Toast.makeText(this, "Enter your PC's Tailscale IP (e.g. 100.x.y.z)", Toast.LENGTH_SHORT).show();
                    return;
                }
                startStreamTo(ip, parsePort());
            }
        });

        muteBtn.setOnClickListener(v -> {
            if (!MicService.isStreaming) return;
            Intent i = new Intent(this, MicService.class).setAction(MicService.ACTION_TOGGLE_MUTE);
            startService(i);
        });
    }

    private void buildSettingsTab() {
        // 1. Audio Quality & Battery Mode Card
        LinearLayout qualCard = card();
        qualCard.addView(label("Audio Quality & Battery Profile", 14, COL_TEXT, true));
        TextView qSub = label("Eco mode cuts radio power 8x via 24kHz ADPCM + DTX radio sleep.", 12, COL_MUTED, false);
        qSub.setPadding(0, dp(3), 0, dp(10));
        qualCard.addView(qSub);

        modeEcoBtn = styledBtn("Eco Saver (24 kHz · 4:1 ADPCM · 96 kbps · DTX)", COL_BTN, COL_BORDER, COL_TEXT);
        modeStdBtn = styledBtn("Standard (48 kHz · 16-bit PCM · 768 kbps · DTX)", COL_BTN, COL_BORDER, COL_TEXT);
        modeLowLatBtn = styledBtn("Ultra-Low Latency (48 kHz · 5 ms Fast-Path)", COL_BTN, COL_BORDER, COL_TEXT);

        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(42));
        mLp.bottomMargin = dp(8);
        qualCard.addView(modeEcoBtn, mLp);
        qualCard.addView(modeStdBtn, mLp);
        qualCard.addView(modeLowLatBtn, mLp);

        modeEcoBtn.setOnClickListener(v -> setPowerMode(0));
        modeStdBtn.setOnClickListener(v -> setPowerMode(1));
        modeLowLatBtn.setOnClickListener(v -> setPowerMode(2));
        settingsTabContainer.addView(qualCard);

        // 2. Microphone DSP & Silence Gate Card (AudioRelay muffled-audio fix + DTX tuning)
        LinearLayout dspCard = card();
        dspCard.addView(label("Microphone Hardware & DTX Silence Gate", 14, COL_TEXT, true));

        voiceDspCheck = new CheckBox(this);
        voiceDspCheck.setText("Hardware Voice DSP (Echo Cancel & Noise Suppress on SoC)");
        voiceDspCheck.setTextColor(COL_TEXT);
        voiceDspCheck.setChecked(prefs.getBoolean("voice_dsp", true));
        dspCard.addView(voiceDspCheck);

        TextView rawHint = label("Tip: Uncheck above for raw unprocessed mic if OEM voice filter sounds muffled.", 11, COL_MUTED, false);
        rawHint.setPadding(0, dp(2), 0, dp(10));
        dspCard.addView(rawHint);

        int savedGate = prefs.getInt("gate_peak", 180);
        gateValLabel = label("DTX Silence Threshold: " + savedGate, 13, COL_TEXT, false);
        dspCard.addView(gateValLabel);
        gateSeek = new SeekBar(this);
        gateSeek.setMax(1500);
        gateSeek.setProgress(savedGate);
        gateSeek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
                gateValLabel.setText("DTX Silence Threshold: " + progress);
                NativeEngine.nativeSetGainAndGate(currentGain(), progress);
            }
            @Override public void onStartTrackingTouch(SeekBar s) {}
            @Override public void onStopTrackingTouch(SeekBar s) { savePrefs(); }
        });
        dspCard.addView(gateSeek);
        settingsTabContainer.addView(dspCard);

        // 3. Auto-Connect, PIN & Screen-Off Battery Unrestricted Card
        LinearLayout sysCard = card();
        sysCard.addView(label("Connection & Screen-Off Reliability", 14, COL_TEXT, true));

        autoAcceptCheck = new CheckBox(this);
        autoAcceptCheck.setText("Allow 1-click Connect from PC Player list");
        autoAcceptCheck.setTextColor(COL_TEXT);
        autoAcceptCheck.setChecked(prefs.getBoolean("auto_accept", true));
        sysCard.addView(autoAcceptCheck);

        TextView pinLbl = label("Optional Security PIN (leave empty if unused):", 12, COL_MUTED, false);
        pinLbl.setPadding(0, dp(8), 0, dp(4));
        sysCard.addView(pinLbl);
        int savedPin = prefs.getInt("pin", 0);
        pinInput = styledInput(savedPin > 0 ? String.valueOf(savedPin) : "", "No PIN", InputType.TYPE_CLASS_NUMBER);
        sysCard.addView(pinInput);

        batteryOptBtn = styledBtn("Enable Unrestricted Screen-Off Battery", COL_BTN, COL_BORDER, COL_TEXT);
        LinearLayout.LayoutParams batLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(44));
        batLp.topMargin = dp(12);
        sysCard.addView(batteryOptBtn, batLp);
        batteryOptBtn.setOnClickListener(v -> requestUnrestrictedBattery());

        settingsTabContainer.addView(sysCard);
    }

    private void switchTab(boolean showServer) {
        serverTabContainer.setVisibility(showServer ? View.VISIBLE : View.GONE);
        settingsTabContainer.setVisibility(showServer ? View.GONE : View.VISIBLE);
        tabServerBtn.setBackground(roundBg(
                showServer ? COL_ACCENT_DARK : COL_BTN,
                showServer ? COL_ACCENT : COL_BORDER, 10));
        tabSettingsBtn.setBackground(roundBg(
                !showServer ? COL_ACCENT_DARK : COL_BTN,
                !showServer ? COL_ACCENT : COL_BORDER, 10));
    }

    private void setPowerMode(int mode) {
        powerMode = mode;
        updatePowerModeButtons();
        savePrefs();
        if (MicService.isStreaming) {
            Toast.makeText(this, "Restart microphone stream to apply new audio profile", Toast.LENGTH_SHORT).show();
        }
    }

    private void updatePowerModeButtons() {
        modeEcoBtn.setBackground(roundBg(
                powerMode == 0 ? COL_ACCENT_DARK : COL_BTN,
                powerMode == 0 ? COL_ACCENT : COL_BORDER, 10));
        modeStdBtn.setBackground(roundBg(
                powerMode == 1 ? COL_ACCENT_DARK : COL_BTN,
                powerMode == 1 ? COL_ACCENT : COL_BORDER, 10));
        modeLowLatBtn.setBackground(roundBg(
                powerMode == 2 ? COL_ACCENT_DARK : COL_BTN,
                powerMode == 2 ? COL_ACCENT : COL_BORDER, 10));
    }

    private int currentGain() {
        return 25 + (gainSeek != null ? gainSeek.getProgress() : 75);
    }

    private int currentGate() {
        return gateSeek != null ? gateSeek.getProgress() : 180;
    }

    private int parsePort() {
        try {
            int p = Integer.parseInt(portInput.getText().toString().trim());
            return (p > 0 && p <= 65535) ? p : 48765;
        } catch (NumberFormatException e) {
            return 48765;
        }
    }

    private int parsePin() {
        if (pinInput == null) return prefs.getInt("pin", 0);
        String s = pinInput.getText().toString().trim();
        if (s.isEmpty()) return 0;
        try {
            return Math.max(0, Integer.parseInt(s));
        } catch (NumberFormatException e) {
            return 0;
        }
    }

    private void savePrefs() {
        if (prefs == null) return;
        prefs.edit()
                .putString("pc_ip", ipInput != null ? ipInput.getText().toString().trim() : "")
                .putInt("pc_port", parsePort())
                .putInt("pin", parsePin())
                .putInt("power_mode", powerMode)
                .putInt("gain_pct", currentGain())
                .putInt("gate_peak", currentGate())
                .putBoolean("voice_dsp", voiceDspCheck == null || voiceDspCheck.isChecked())
                .putBoolean("auto_accept", autoAcceptCheck == null || autoAcceptCheck.isChecked())
                .apply();
    }

    private void startStreamTo(String ip, int port) {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestRequiredPermissions();
            return;
        }
        savePrefs();
        Intent svc = new Intent(this, MicService.class)
                .setAction(MicService.ACTION_START)
                .putExtra(MicService.EXTRA_IP, ip)
                .putExtra(MicService.EXTRA_PORT, port)
                .putExtra(MicService.EXTRA_PIN, parsePin())
                .putExtra(MicService.EXTRA_POWER_MODE, powerMode)
                .putExtra(MicService.EXTRA_VOICE_DSP, voiceDspCheck.isChecked())
                .putExtra(MicService.EXTRA_GAIN, currentGain())
                .putExtra(MicService.EXTRA_GATE, currentGate());
        if (Build.VERSION.SDK_INT >= 26) {
            startForegroundService(svc);
        } else {
            startService(svc);
        }
    }

    private void stopStream() {
        Intent svc = new Intent(this, MicService.class).setAction(MicService.ACTION_STOP);
        startService(svc);
    }

    private void pollDiscoveryAndTelemetry() {
        long disc = NativeEngine.nativePollDiscovery();
        if (disc != 0) {
            boolean isInvite = ((disc >>> 62) & 1L) != 0;
            int port = (int) ((disc >>> 32) & 0xFFFFL);
            int ipPacked = (int) (disc & 0xFFFFFFFFL);
            if (ipPacked != 0) {
                discoveredIp = NativeEngine.unpackIpv4(ipPacked);
                discoveredPort = port > 0 ? port : 48765;
                discoveredPcBanner.setText("PC Found:  " + discoveredIp + ":" + discoveredPort);
                discoveredPcBanner.setTextColor(COL_ACCENT);
                connectDiscoveredBtn.setText("Connect to " + discoveredIp);
                connectDiscoveredBtn.setVisibility(View.VISIBLE);
                if (ipInput.getText().toString().trim().isEmpty()) {
                    ipInput.setText(discoveredIp);
                }

                if (isInvite && !MicService.isStreaming && autoAcceptCheck.isChecked()) {
                    ipInput.setText(discoveredIp);
                    portInput.setText(String.valueOf(discoveredPort));
                    startStreamTo(discoveredIp, discoveredPort);
                }
            }
        }

        if (MicService.isStreaming) {
            long t = NativeEngine.nativeReadTelemetry();
            boolean alive = ((t >>> 62) & 1L) != 0;
            boolean dtx = ((t >>> 61) & 1L) != 0;
            boolean remoteStop = ((t >>> 60) & 1L) != 0;
            int rttTenths = (int) ((t >>> 48) & 0xFFFL);
            int peak = (int) ((t >>> 32) & 0xFFFFL);
            long pkts = t & 0xFFFFFFFFL;

            if (remoteStop) {
                stopStream();
                return;
            }

            startStopBtn.setText("Stop Streaming");
            startStopBtn.setBackground(roundBg(COL_DANGER, COL_DANGER, 10));
            startStopBtn.setTextColor(COL_TEXT);
            muteBtn.setEnabled(true);
            muteBtn.setText(MicService.isMuted ? "Unmute" : "Mute");
            muteBtn.setBackground(roundBg(
                    MicService.isMuted ? 0xFF78350F : COL_BTN,
                    MicService.isMuted ? COL_WARN : COL_BORDER, 10));

            vuBar.setProgress(MicService.isMuted ? 0 : Math.min(1000, peak));

            if (MicService.isMuted) {
                statusBadge.setText("Muted · " + MicService.activeTarget);
                statusBadge.setTextColor(COL_WARN);
            } else if (dtx) {
                statusBadge.setText("Live (DTX Radio-Sleep) · " + MicService.activeTarget);
                statusBadge.setTextColor(COL_ACCENT);
            } else {
                statusBadge.setText("Live Streaming · " + MicService.activeTarget);
                statusBadge.setTextColor(COL_ACCENT);
            }

            String rttStr = rttTenths > 0 ? String.format("%.1f ms", rttTenths / 10.0f) : "-- ms";
            String linkStr = alive ? "PC Linked" : "Sending UDP...";
            telemetryLabel.setText(linkStr + "   |   RTT: " + rttStr + "   |   Packets: " + pkts);
        } else {
            startStopBtn.setText("Start Microphone");
            startStopBtn.setBackground(roundBg(COL_ACCENT, COL_ACCENT, 10));
            startStopBtn.setTextColor(COL_BG);
            muteBtn.setEnabled(false);
            muteBtn.setText("Mute");
            muteBtn.setBackground(roundBg(COL_BTN, COL_BORDER, 10));
            vuBar.setProgress(0);

            if (MicService.lastErrorCode != 0) {
                statusBadge.setText("Audio Error (" + MicService.lastErrorCode + ")");
                statusBadge.setTextColor(COL_DANGER);
            } else {
                statusBadge.setText("Idle — Ready to Connect");
                statusBadge.setTextColor(COL_TEXT);
                telemetryLabel.setText("Tap Start or click Connect on your PC's MicPhone Player");
            }
        }
    }

    private void refreshLocalIps() {
        String tsIp = null;
        String lanIp = null;
        try {
            for (NetworkInterface nif : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!nif.isUp() || nif.isLoopback()) continue;
                for (InetAddress addr : Collections.list(nif.getInetAddresses())) {
                    if (!(addr instanceof Inet4Address)) continue;
                    byte[] b = addr.getAddress();
                    int o0 = b[0] & 0xFF;
                    int o1 = b[1] & 0xFF;
                    String s = addr.getHostAddress();
                    if (o0 == 100 && o1 >= 64 && o1 <= 127) {
                        tsIp = s;
                    } else if (o0 == 192 || o0 == 10 || o0 == 172) {
                        lanIp = s;
                    }
                }
            }
        } catch (Exception ignored) {}

        StringBuilder sb = new StringBuilder();
        if (tsIp != null) {
            sb.append("Tailscale: ").append(tsIp);
        } else {
            sb.append("Tailscale: Off");
        }
        if (lanIp != null) {
            sb.append("   |   LAN/USB: ").append(lanIp);
        }
        phoneIpsLabel.setText(sb.toString());
    }

    private void refreshBatteryButtonText() {
        if (batteryOptBtn == null) return;
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null && pm.isIgnoringBatteryOptimizations(getPackageName())) {
            batteryOptBtn.setText("Screen-Off Battery: Unrestricted (OK)");
            batteryOptBtn.setBackground(roundBg(COL_ACCENT_DARK, COL_ACCENT, 10));
        } else {
            batteryOptBtn.setText("Allow Unrestricted Screen-Off Battery");
            batteryOptBtn.setBackground(roundBg(COL_BTN, COL_WARN, 10));
        }
    }

    private void requestUnrestrictedBattery() {
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null && !pm.isIgnoringBatteryOptimizations(getPackageName())) {
            try {
                Intent i = new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS);
                i.setData(Uri.parse("package:" + getPackageName()));
                startActivity(i);
            } catch (Exception e) {
                startActivity(new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS));
            }
        } else {
            Toast.makeText(this, "Already unrestricted for screen-off streaming!", Toast.LENGTH_SHORT).show();
        }
    }

    private void requestRequiredPermissions() {
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED
                    || checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{
                        Manifest.permission.RECORD_AUDIO,
                        Manifest.permission.POST_NOTIFICATIONS
                }, REQ_PERMS);
            }
        } else if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQ_PERMS);
        }
    }
}

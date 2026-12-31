(() => {
  const connPill = document.getElementById("connPill");
  const connText = document.getElementById("connText");
  const targetDeviceLabel = document.getElementById("targetDeviceLabel");
  const micBtn = document.getElementById("micBtn");
  const micBtnLabel = document.getElementById("micBtnLabel");
  const muteBtn = document.getElementById("muteBtn");
  const pttModeBtn = document.getElementById("pttModeBtn");
  const vuCanvas = document.getElementById("vuCanvas");
  const rttVal = document.getElementById("rttVal");
  const bufVal = document.getElementById("bufVal");
  const wakeVal = document.getElementById("wakeVal");
  const srBadge = document.getElementById("srBadge");
  const micSelect = document.getElementById("micSelect");
  const refreshMicsBtn = document.getElementById("refreshMicsBtn");
  const gainRange = document.getElementById("gainRange");
  const gainVal = document.getElementById("gainVal");
  const chkEcho = document.getElementById("chkEcho");
  const chkNoise = document.getElementById("chkNoise");
  const chkAgc = document.getElementById("chkAgc");
  const chkWake = document.getElementById("chkWake");
  const secureHint = document.getElementById("secureHint");
  const pinModal = document.getElementById("pinModal");
  const pinForm = document.getElementById("pinForm");
  const pinInput = document.getElementById("pinInput");
  const pinError = document.getElementById("pinError");

  const ctx2d = vuCanvas.getContext("2d");
  const urlParams = new URLSearchParams(window.location.search);

  let savedPin = urlParams.get("pin") || "";
  let ws = null;
  let reconnectTimer = null;
  let pingTimer = null;
  let authenticated = false;
  let serverSampleRate = 48000;

  let streaming = false;
  let muted = false;
  let pttMode = false;
  let audioCtx = null;
  let mediaStream = null;
  let sourceNode = null;
  let workletNode = null;
  let wakeLock = null;

  let localPeak = 0;
  let serverRms = 0;
  let lastRttMs = null;
  let seqFallback = 0;

  if (!window.isSecureContext) {
    secureHint.style.display = "block";
    secureHint.textContent =
      "Microphone capture requires HTTPS on mobile browsers. Open the Tailscale HTTPS URL (https://...) instead of http://.";
  }

  function setConnState(state, label) {
    connPill.className = `pill ${state}`;
    connText.textContent = label;
  }

  function detectDeviceName() {
    const ua = navigator.userAgent || "";
    if (/Android/i.test(ua)) return "Android Phone";
    if (/iPhone/i.test(ua)) return "iPhone";
    if (/iPad/i.test(ua)) return "iPad";
    return "Mobile Browser";
  }

  async function refreshMicList() {
    if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) return;
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      const prev = micSelect.value;
      micSelect.innerHTML = '<option value="">Default Microphone</option>';
      devices
        .filter((d) => d.kind === "audioinput")
        .forEach((d, idx) => {
          const opt = document.createElement("option");
          opt.value = d.deviceId;
          opt.textContent = d.label || `Microphone ${idx + 1}`;
          micSelect.appendChild(opt);
        });
      if (prev) micSelect.value = prev;
    } catch {
      // Ignore permission restrictions before getUserMedia
    }
  }

  async function acquireWakeLock() {
    if (!chkWake.checked || !("wakeLock" in navigator) || !streaming) {
      await releaseWakeLock();
      return;
    }
    try {
      wakeLock = await navigator.wakeLock.request("screen");
      wakeVal.textContent = "On";
      wakeLock.addEventListener("release", () => {
        wakeVal.textContent = "Off";
      });
    } catch {
      wakeVal.textContent = "N/A";
    }
  }

  async function releaseWakeLock() {
    if (wakeLock) {
      try {
        await wakeLock.release();
      } catch {}
      wakeLock = null;
    }
    wakeVal.textContent = "Off";
  }

  function sendHello() {
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    ws.send(
      JSON.stringify({
        type: "hello",
        deviceName: detectDeviceName(),
        sampleRate: serverSampleRate,
        pin: savedPin,
      })
    );
  }

  function connectWS() {
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
      return;
    }
    clearTimeout(reconnectTimer);
    setConnState("warn", "Connecting");

    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const qs = savedPin ? `?pin=${encodeURIComponent(savedPin)}` : "";
    ws = new WebSocket(`${proto}//${window.location.host}/ws/audio${qs}`);
    ws.binaryType = "arraybuffer";

    ws.onopen = () => {
      setConnState("ok", "Connected");
      clearInterval(pingTimer);
      pingTimer = setInterval(() => {
        if (ws && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "ping", t: performance.now(), rttMs: lastRttMs }));
        }
      }, 2000);
    };

    ws.onmessage = (event) => {
      if (typeof event.data !== "string") return;
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch {
        return;
      }

      if (msg.type === "welcome") {
        serverSampleRate = msg.server_sample_rate || 48000;
        srBadge.textContent = `${serverSampleRate} Hz`;
        if (msg.paired_mic) {
          targetDeviceLabel.textContent = `PC Mic: ${msg.paired_mic}`;
        } else if (msg.target_device) {
          targetDeviceLabel.textContent = `PC Out: ${msg.target_device}`;
        }
        authenticated = Boolean(msg.authenticated);
        if (!authenticated && msg.pin_required) {
          pinModal.classList.add("show");
          setConnState("warn", "PIN Needed");
        } else {
          pinModal.classList.remove("show");
          sendHello();
        }
      } else if (msg.type === "auth_ok") {
        authenticated = true;
        pinError.style.display = "none";
        pinModal.classList.remove("show");
        setConnState("ok", "Connected");
        sendHello();
      } else if (msg.type === "auth_error") {
        authenticated = false;
        pinError.textContent = msg.message || "Invalid PIN";
        pinError.style.display = "block";
        pinModal.classList.add("show");
      } else if (msg.type === "pong" && typeof msg.t === "number") {
        lastRttMs = Math.round(performance.now() - msg.t);
        rttVal.textContent = `${lastRttMs} ms`;
      } else if (msg.type === "telemetry" && msg.stats) {
        bufVal.textContent = `${msg.stats.buffer_ms} ms`;
        serverRms = msg.stats.rms || 0;
      } else if (msg.type === "remote_mute") {
        setMuted(Boolean(msg.muted), false);
      } else if (msg.type === "replaced") {
        setConnState("err", "Replaced");
        stopMic();
      }
    };

    ws.onclose = (ev) => {
      clearInterval(pingTimer);
      authenticated = false;
      if (ev.code === 4001) {
        setConnState("err", "Taken Over");
        return;
      }
      setConnState("err", "Reconnecting");
      reconnectTimer = setTimeout(connectWS, 1500);
    };

    ws.onerror = () => {
      setConnState("err", "Error");
    };
  }

  function updateMicButtonUI() {
    if (!streaming) {
      micBtn.className = "mic-btn";
      micBtnLabel.textContent = pttMode ? "Hold to Talk" : "Tap to Start";
      muteBtn.disabled = true;
      muteBtn.textContent = "Mute";
      muteBtn.className = "btn";
    } else if (muted) {
      micBtn.className = "mic-btn muted";
      micBtnLabel.textContent = "Muted";
      muteBtn.disabled = false;
      muteBtn.textContent = "Unmute";
      muteBtn.className = "btn warn";
    } else {
      micBtn.className = "mic-btn live";
      micBtnLabel.textContent = pttMode ? "Talking..." : "Live (Tap Stop)";
      muteBtn.disabled = false;
      muteBtn.textContent = "Mute";
      muteBtn.className = "btn";
    }
  }

  function setMuted(nextMuted, notifyServer = true) {
    muted = nextMuted;
    if (workletNode) {
      workletNode.port.postMessage({ muted });
    }
    if (notifyServer && ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "mute", muted }));
    }
    updateMicButtonUI();
  }

  async function startMic() {
    if (streaming) return;
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
      alert("getUserMedia is unavailable. Please open this page over Tailscale HTTPS.");
      return;
    }

    const audioConstraints = {
      echoCancellation: chkEcho.checked,
      noiseSuppression: chkNoise.checked,
      autoGainControl: chkAgc.checked,
      channelCount: 1,
    };
    if (micSelect.value) {
      audioConstraints.deviceId = { exact: micSelect.value };
    }

    try {
      mediaStream = await navigator.mediaDevices.getUserMedia({
        audio: audioConstraints,
        video: false,
      });
      await refreshMicList();

      const AudioContextCtor = window.AudioContext || window.webkitAudioContext;
      audioCtx = new AudioContextCtor({ latencyHint: "interactive" });
      if (audioCtx.state === "suspended") {
        await audioCtx.resume();
      }

      sourceNode = audioCtx.createMediaStreamSource(mediaStream);
      const gainValue = Number(gainRange.value) / 100;

      if (audioCtx.audioWorklet) {
        await audioCtx.audioWorklet.addModule("/static/pcm-processor.js");
        workletNode = new AudioWorkletNode(audioCtx, "pcm-capture-processor", {
          numberOfInputs: 1,
          numberOfOutputs: 0,
          channelCount: 1,
          processorOptions: {
            targetSampleRate: serverSampleRate,
            frameSamples: Math.round(serverSampleRate * 0.01),
          },
        });
        workletNode.port.postMessage({ gain: gainValue, muted });
        workletNode.port.onmessage = (ev) => {
          const d = ev.data;
          if (!d) return;
          if (d.type === "pcm") {
            if (ws && ws.readyState === WebSocket.OPEN && authenticated) {
              ws.send(d.buffer);
            }
          } else if (d.type === "level") {
            localPeak = d.peak || 0;
          }
        };
        sourceNode.connect(workletNode);
      } else {
        // Fallback for older webviews without AudioWorklet
        const proc = audioCtx.createScriptProcessor(1024, 1, 1);
        const ratio = audioCtx.sampleRate / serverSampleRate;
        proc.onaudioprocess = (ev) => {
          const input = ev.inputBuffer.getChannelData(0);
          const outLen = Math.max(1, Math.round(input.length / ratio));
          const buf = new ArrayBuffer(12 + outLen * 2);
          const view = new DataView(buf);
          view.setUint8(0, 0x4d);
          view.setUint8(1, 0x50);
          view.setUint8(2, 0x30);
          view.setUint8(3, 0x31);
          view.setUint32(4, seqFallback++ >>> 0, true);
          view.setUint32(8, Math.floor(performance.now()) >>> 0, true);
          let peak = 0;
          const g = muted ? 0 : Number(gainRange.value) / 100;
          for (let i = 0; i < outLen; i++) {
            const idx = Math.min(input.length - 1, Math.floor(i * ratio));
            const s = Math.max(-1, Math.min(1, input[idx] * g));
            peak = Math.max(peak, Math.abs(s));
            view.setInt16(12 + i * 2, Math.round(s * 32767), true);
          }
          localPeak = peak;
          if (ws && ws.readyState === WebSocket.OPEN && authenticated) {
            ws.send(buf);
          }
        };
        sourceNode.connect(proc);
        proc.connect(audioCtx.destination);
        workletNode = { disconnect: () => proc.disconnect(), port: { postMessage: () => {} } };
      }

      streaming = true;
      muted = false;
      updateMicButtonUI();
      await acquireWakeLock();
      sendHello();
    } catch (err) {
      await stopMic();
      alert(`Could not access microphone: ${err.message || err}`);
    }
  }

  async function stopMic() {
    streaming = false;
    muted = false;
    localPeak = 0;
    if (workletNode) {
      try {
        workletNode.disconnect();
      } catch {}
      workletNode = null;
    }
    if (sourceNode) {
      try {
        sourceNode.disconnect();
      } catch {}
      sourceNode = null;
    }
    if (mediaStream) {
      mediaStream.getTracks().forEach((t) => t.stop());
      mediaStream = null;
    }
    if (audioCtx) {
      try {
        await audioCtx.close();
      } catch {}
      audioCtx = null;
    }
    await releaseWakeLock();
    updateMicButtonUI();
  }

  async function restartMicIfLive() {
    if (!streaming) return;
    await stopMic();
    await startMic();
  }

  micBtn.addEventListener("click", () => {
    if (pttMode) return;
    if (streaming) stopMic();
    else startMic();
  });

  micBtn.addEventListener("pointerdown", (e) => {
    if (!pttMode) return;
    e.preventDefault();
    startMic();
  });

  const endPtt = () => {
    if (pttMode && streaming) stopMic();
  };
  micBtn.addEventListener("pointerup", endPtt);
  micBtn.addEventListener("pointercancel", endPtt);
  micBtn.addEventListener("pointerleave", endPtt);

  muteBtn.addEventListener("click", () => {
    if (!streaming) return;
    setMuted(!muted, true);
  });

  pttModeBtn.addEventListener("click", async () => {
    pttMode = !pttMode;
    pttModeBtn.textContent = pttMode ? "Mode: Hold (PTT)" : "Mode: Toggle";
    pttModeBtn.className = pttMode ? "btn active" : "btn";
    if (pttMode && streaming) await stopMic();
    updateMicButtonUI();
  });

  gainRange.addEventListener("input", () => {
    const pct = Number(gainRange.value);
    gainVal.textContent = `${pct}%`;
    if (workletNode) {
      workletNode.port.postMessage({ gain: pct / 100 });
    }
  });

  [chkEcho, chkNoise, chkAgc, micSelect].forEach((el) => {
    el.addEventListener("change", restartMicIfLive);
  });

  chkWake.addEventListener("change", acquireWakeLock);
  refreshMicsBtn.addEventListener("click", refreshMicList);

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && streaming) {
      acquireWakeLock();
    }
  });

  pinForm.addEventListener("submit", (e) => {
    e.preventDefault();
    savedPin = pinInput.value.trim();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "auth", pin: savedPin }));
    } else {
      connectWS();
    }
  });

  // Smooth VU meter render loop
  let smoothLevel = 0;
  function drawMeter() {
    const target = streaming && !muted ? Math.max(localPeak, serverRms * 1.4) : 0;
    smoothLevel = smoothLevel * 0.72 + Math.min(1, target) * 0.28;

    const w = vuCanvas.width;
    const h = vuCanvas.height;
    ctx2d.clearRect(0, 0, w, h);

    const bars = 36;
    const gap = 4;
    const barW = (w - gap * (bars + 1)) / bars;
    const lit = Math.round(smoothLevel * bars);

    for (let i = 0; i < bars; i++) {
      const x = gap + i * (barW + gap);
      const active = i < lit;
      if (!active) {
        ctx2d.fillStyle = "rgba(148, 163, 184, 0.14)";
      } else if (i > bars * 0.85) {
        ctx2d.fillStyle = "#ef4444";
      } else if (i > bars * 0.65) {
        ctx2d.fillStyle = "#f59e0b";
      } else {
        ctx2d.fillStyle = "#10b981";
      }
      const barH = h - 14;
      ctx2d.fillRect(x, 7, barW, barH);
    }

    requestAnimationFrame(drawMeter);
  }

  refreshMicList();
  updateMicButtonUI();
  connectWS();
  requestAnimationFrame(drawMeter);
})();

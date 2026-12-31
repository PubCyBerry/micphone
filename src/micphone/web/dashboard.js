(() => {
  const hostSummary = document.getElementById("hostSummary");
  const clientPill = document.getElementById("clientPill");
  const clientPillText = document.getElementById("clientPillText");
  const tsBadge = document.getElementById("tsBadge");
  const connectUrlBox = document.getElementById("connectUrlBox");
  const copyUrlBtn = document.getElementById("copyUrlBtn");
  const peerList = document.getElementById("peerList");
  const refreshPeersBtn = document.getElementById("refreshPeersBtn");
  const deviceSelect = document.getElementById("deviceSelect");
  const devApiLabel = document.getElementById("devApiLabel");
  const srText = document.getElementById("srText");
  const pairedMicCallout = document.getElementById("pairedMicCallout");
  const probeBtn = document.getElementById("probeBtn");
  const probeResult = document.getElementById("probeResult");
  const pcMuteBtn = document.getElementById("pcMuteBtn");
  const disconnectBtn = document.getElementById("disconnectBtn");
  const pcVuCanvas = document.getElementById("pcVuCanvas");
  const pcBufVal = document.getElementById("pcBufVal");
  const pcRttVal = document.getElementById("pcRttVal");
  const pcErrVal = document.getElementById("pcErrVal");
  const bufRange = document.getElementById("bufRange");
  const bufTargetVal = document.getElementById("bufTargetVal");
  const pcGainRange = document.getElementById("pcGainRange");
  const pcGainVal = document.getElementById("pcGainVal");
  const gateRange = document.getElementById("gateRange");
  const gateVal = document.getElementById("gateVal");

  const ctx2d = pcVuCanvas.getContext("2d");
  let currentRms = 0;
  let currentMuted = false;
  let currentConnectUrl = "";

  async function postConfig(body) {
    const res = await fetch("/api/config", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const data = await res.json();
    if (!res.ok) {
      alert(data.error || "Failed to update configuration");
      return null;
    }
    applyInitPayload(data);
    return data;
  }

  function renderPeers(ts) {
    if (!ts || !ts.running) {
      tsBadge.className = "pill err";
      tsBadge.innerHTML = '<span class="dot"></span><span>Tailscale Offline</span>';
      peerList.innerHTML = `<div class="hint">${ts?.error || "Tailscale is not running."}</div>`;
      return;
    }

    tsBadge.className = "pill ok";
    tsBadge.innerHTML = `<span class="dot"></span><span>${ts.hostname || "Tailscale"}</span>`;

    const peers = ts.peers || [];
    const mobileOrOnline = peers.filter((p) => p.online || p.os === "android" || p.os === "ios");
    const list = mobileOrOnline.length ? mobileOrOnline : peers.slice(0, 6);
    if (!list.length) {
      peerList.innerHTML = '<div class="hint">No other Tailscale peers found.</div>';
      return;
    }

    peerList.innerHTML = "";
    list.forEach((p) => {
      const item = document.createElement("div");
      item.className = "peer-item";
      const pillCls = p.online ? "ok" : "warn";
      const pillTxt = p.online ? "Online" : "Offline";
      item.innerHTML = `
        <div>
          <strong>${p.hostname}</strong>
          <span class="hint">(${p.os} · ${p.ipv4 || "no IP"})</span>
        </div>
        <span class="pill ${pillCls}"><span class="dot"></span><span>${pillTxt}</span></span>
      `;
      peerList.appendChild(item);
    });
  }

  function renderDevices(audio) {
    const devices = audio.devices || [];
    const cur = audio.current_device;
    deviceSelect.innerHTML = "";
    devices.forEach((d) => {
      const opt = document.createElement("option");
      opt.value = String(d.index);
      const tag = d.is_virtual ? ` [Virtual: ${d.virtual_label}]` : "";
      opt.textContent = `[${d.index}] ${d.name} (${d.hostapi})${tag}`;
      if (cur && cur.index === d.index) opt.selected = true;
      deviceSelect.appendChild(opt);
    });
    updateCurrentDeviceInfo(cur, audio.sample_rate);
  }

  function updateCurrentDeviceInfo(cur, sampleRate) {
    if (!cur) {
      devApiLabel.textContent = "--";
      srText.textContent = "-- Hz";
      pairedMicCallout.className = "callout warn";
      pairedMicCallout.textContent = "No output device selected.";
      return;
    }
    devApiLabel.textContent = cur.hostapi;
    srText.textContent = `${sampleRate || cur.default_samplerate} Hz`;
    if (cur.paired_mic_name) {
      pairedMicCallout.className = "callout";
      pairedMicCallout.innerHTML = `<strong>Windows Microphone Ready:</strong> In Discord, Zoom, OBS, or Windows Sound Settings, choose <strong>${cur.paired_mic_name}</strong> as your input microphone.`;
      probeBtn.disabled = false;
    } else {
      pairedMicCallout.className = "callout warn";
      pairedMicCallout.innerHTML =
        "This output device has no paired virtual microphone. To expose your phone as a system mic, install <strong>VB-Audio Virtual Cable</strong> or pick a virtual loopback output above.";
      probeBtn.disabled = true;
    }
  }

  function updateTelemetry(client, stats) {
    if (client) {
      clientPill.className = client.muted ? "pill warn" : "pill ok";
      clientPillText.textContent = client.muted
        ? `${client.device_name} (Muted)`
        : `${client.device_name} · Live`;
      pcRttVal.textContent = client.rtt_ms != null ? `${client.rtt_ms} ms` : "-- ms";
      disconnectBtn.disabled = false;
    } else {
      clientPill.className = "pill warn";
      clientPillText.textContent = "Waiting for Phone";
      pcRttVal.textContent = "-- ms";
      disconnectBtn.disabled = true;
    }

    if (stats) {
      currentRms = stats.rms || 0;
      currentMuted = Boolean(stats.muted);
      pcBufVal.textContent = `${stats.buffer_ms} ms`;
      pcErrVal.textContent = `${stats.underruns} / ${stats.packets_lost}`;
      pcMuteBtn.textContent = currentMuted ? "Unmute Phone" : "Mute Phone";
      pcMuteBtn.className = currentMuted ? "btn warn" : "btn";
    }
  }

  function applyInitPayload(data) {
    currentConnectUrl = data.connect_url || data.public_url || data.local_url || "";
    connectUrlBox.textContent = currentConnectUrl;
    hostSummary.textContent = data.public_url
      ? `Tailscale HTTPS: ${data.public_url}`
      : `Local URL: ${data.local_url || window.location.origin}`;

    renderPeers(data.tailscale);
    if (data.audio) {
      renderDevices(data.audio);
      const st = data.audio.stats;
      if (st) {
        bufRange.value = st.target_buffer_ms;
        bufTargetVal.textContent = `${st.target_buffer_ms} ms`;
        const gPct = Math.round((st.gain ?? 1) * 100);
        pcGainRange.value = gPct;
        pcGainVal.textContent = `${gPct}%`;
        gateRange.value = st.noise_gate ?? 0;
        gateVal.textContent = Number(st.noise_gate ?? 0).toFixed(3);
      }
      updateTelemetry(data.client, st);
    }
  }

  async function loadStatus(refresh = false) {
    const res = await fetch(`/api/status${refresh ? "?refresh=1" : ""}`);
    const data = await res.json();
    applyInitPayload(data);
  }

  function connectDashboardWS() {
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(`${proto}//${window.location.host}/ws/dashboard`);
    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === "init") {
          applyInitPayload(msg);
        } else if (msg.type === "telemetry") {
          updateTelemetry(msg.client, msg.stats);
          if (msg.current_device) {
            updateCurrentDeviceInfo(msg.current_device, msg.current_device.default_samplerate);
          }
        }
      } catch {}
    };
    ws.onclose = () => setTimeout(connectDashboardWS, 1500);
  }

  copyUrlBtn.addEventListener("click", async () => {
    if (!currentConnectUrl) return;
    await navigator.clipboard.writeText(currentConnectUrl);
    const prev = copyUrlBtn.textContent;
    copyUrlBtn.textContent = "Copied!";
    setTimeout(() => (copyUrlBtn.textContent = prev), 1500);
  });

  refreshPeersBtn.addEventListener("click", () => loadStatus(true));

  deviceSelect.addEventListener("change", () => {
    postConfig({ device_index: Number(deviceSelect.value) });
  });

  let sliderDebounce = null;
  function scheduleConfigUpdate(payload) {
    clearTimeout(sliderDebounce);
    sliderDebounce = setTimeout(() => postConfig(payload), 80);
  }

  bufRange.addEventListener("input", () => {
    bufTargetVal.textContent = `${bufRange.value} ms`;
    scheduleConfigUpdate({ target_buffer_ms: Number(bufRange.value) });
  });

  pcGainRange.addEventListener("input", () => {
    pcGainVal.textContent = `${pcGainRange.value}%`;
    scheduleConfigUpdate({ gain: Number(pcGainRange.value) / 100 });
  });

  gateRange.addEventListener("input", () => {
    const val = Number(gateRange.value);
    gateVal.textContent = val.toFixed(3);
    scheduleConfigUpdate({ noise_gate: val });
  });

  pcMuteBtn.addEventListener("click", () => {
    postConfig({ muted: !currentMuted });
  });

  disconnectBtn.addEventListener("click", async () => {
    await fetch("/api/disconnect-client", { method: "POST" });
    await loadStatus(false);
  });

  probeBtn.addEventListener("click", async () => {
    probeResult.style.display = "block";
    probeResult.textContent = "Testing virtual cable loopback...";
    const res = await fetch("/api/probe", { method: "POST", body: "{}" });
    const data = await res.json();
    probeResult.style.color = data.ok ? "#6ee7b7" : "#fca5a5";
    probeResult.textContent = data.message;
  });

  let smooth = 0;
  function drawPcMeter() {
    smooth = smooth * 0.72 + Math.min(1, currentMuted ? 0 : currentRms * 1.8) * 0.28;
    const w = pcVuCanvas.width;
    const h = pcVuCanvas.height;
    ctx2d.clearRect(0, 0, w, h);
    const bars = 40;
    const gap = 4;
    const barW = (w - gap * (bars + 1)) / bars;
    const lit = Math.round(smooth * bars);
    for (let i = 0; i < bars; i++) {
      const x = gap + i * (barW + gap);
      if (i >= lit) ctx2d.fillStyle = "rgba(148, 163, 184, 0.14)";
      else if (i > bars * 0.85) ctx2d.fillStyle = "#ef4444";
      else if (i > bars * 0.65) ctx2d.fillStyle = "#f59e0b";
      else ctx2d.fillStyle = "#10b981";
      ctx2d.fillRect(x, 7, barW, h - 14);
    }
    requestAnimationFrame(drawPcMeter);
  }

  loadStatus(false);
  connectDashboardWS();
  requestAnimationFrame(drawPcMeter);
})();

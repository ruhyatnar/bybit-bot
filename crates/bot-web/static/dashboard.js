(function () {
  "use strict";

  const state = {
    csrfToken: "",
    canKill: false,
    lastFocusedBeforeDialog: null,
    suppressDialogFocusRestore: false,
  };

  function byId(id) {
    return document.getElementById(id);
  }

  const els = {
    banner: byId("status-banner"),
    bannerText: byId("status-banner-text"),
    headerPair: byId("header-pair"),
    headerMode: byId("header-mode"),
    headerModeText: byId("header-mode-text"),
    refreshBtn: byId("refresh-btn"),
    openKillBtn: byId("open-kill-btn"),
    logoutBtn: byId("logout-btn"),
    riskPanel: byId("risk-panel"),
    riskBadge: byId("risk-badge"),
    riskBadgeText: byId("risk-badge-text"),
    metricKilled: byId("metric-killed"),
    metricStartEquity: byId("metric-start-equity"),
    metricBaseline: byId("metric-baseline"),
    riskMessage: byId("risk-message"),
    metaOperator: byId("meta-operator"),
    metaStateCapital: byId("meta-state-capital"),
    metaChecked: byId("meta-checked"),
    killHint: byId("kill-hint"),
    cfgMode: byId("cfg-mode"),
    cfgLive: byId("cfg-live"),
    cfgCapital: byId("cfg-capital"),
    cfgRiskTrade: byId("cfg-risk-trade"),
    cfgDailyLoss: byId("cfg-daily-loss"),
    cfgMaxDd: byId("cfg-max-dd"),
    cfgMaxPos: byId("cfg-max-pos"),
    cfgFee: byId("cfg-fee"),
    cfgEma: byId("cfg-ema"),
    cfgSl: byId("cfg-sl"),
    cfgAge: byId("cfg-age"),
    intState: byId("int-state"),
    intDb: byId("int-db"),
    killDialog: byId("kill-dialog"),
    killForm: byId("kill-form"),
    killInput: byId("kill-confirm-input"),
    killCheck: byId("kill-confirm-check"),
    killError: byId("kill-dialog-error"),
    killCancelBtn: byId("kill-cancel-btn"),
    killConfirmBtn: byId("kill-confirm-btn"),
    positionsBody: byId("positions-body"),
    tradesBody: byId("trades-body"),
    pnlEmpty: byId("pnl-empty"),
    pnlEmptyTitle: byId("pnl-empty-title"),
    pnlEmptyDesc: byId("pnl-empty-desc"),
    pnlList: byId("pnl-list"),
    pnlRealized: byId("pnl-realized"),
    pnlFees: byId("pnl-fees"),
    pnlClosed: byId("pnl-closed"),
    pnlWins: byId("pnl-wins"),
    pnlOpen: byId("pnl-open"),
  };

  function setBanner(variant, message) {
    if (!els.banner || !els.bannerText) {
      return;
    }
    els.banner.className = "notice-bar";
    if (!message) {
      els.banner.hidden = true;
      els.bannerText.textContent = "";
      return;
    }
    if (variant) {
      els.banner.classList.add("notice-bar--" + variant);
    }
    els.bannerText.textContent = message;
    els.banner.hidden = false;
  }

  function setTag(el, textEl, variant, label) {
    if (!el || !textEl) {
      return;
    }
    el.className = "status-tag status-tag--" + variant;
    textEl.textContent = label;
  }

  function formatPercent(value) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      return "-";
    }
    return (value * 100).toFixed(2).replace(/\.00$/, "") + "%";
  }

  function formatUsdt(value) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      return "-";
    }
    return (
      new Intl.NumberFormat("en-US", {
        minimumFractionDigits: 2,
        maximumFractionDigits: 2,
      }).format(value) + " USDT"
    );
  }

  function formatUnixUtc(epochSecs) {
    if (typeof epochSecs !== "number" || !Number.isFinite(epochSecs)) {
      return "-";
    }
    const iso = new Date(epochSecs * 1000).toISOString();
    return iso.slice(0, 19).replace("T", " ") + " UTC";
  }

  function formatNumber(value, digits) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      return "-";
    }
    return value.toFixed(digits);
  }

  function messageRow(tbody, cols, title, desc) {
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = cols;
    td.className = "empty-cell";
    const strong = document.createElement("span");
    strong.className = "empty-title";
    strong.textContent = title;
    td.appendChild(strong);
    if (desc) {
      td.appendChild(document.createTextNode(desc));
    }
    tr.appendChild(td);
    tbody.replaceChildren(tr);
  }

  // cells: [teks, kelas opsional]; semua lewat textContent.
  function renderRows(tbody, cols, rows, emptyTitle, emptyDesc) {
    if (!tbody) {
      return;
    }
    if (rows.length === 0) {
      messageRow(tbody, cols, emptyTitle, emptyDesc);
      return;
    }
    const trs = rows.map(function (cells) {
      const tr = document.createElement("tr");
      cells.forEach(function (cell) {
        const td = document.createElement("td");
        td.textContent = cell[0];
        if (cell[1]) {
          td.className = cell[1];
        }
        tr.appendChild(td);
      });
      return tr;
    });
    tbody.replaceChildren.apply(tbody, trs);
  }

  async function fetchDb(path) {
    const response = await fetch(path, {
      method: "GET",
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (response.status === 401) {
      await response.text().catch(function () {});
      window.location.assign("/login");
      return { unauthorized: true };
    }
    if (response.status === 503) {
      await response.text().catch(function () {});
      return { unavailable: true };
    }
    if (!response.ok) {
      await response.text().catch(function () {});
      return { failed: response.status };
    }
    return { data: await response.json() };
  }

  function showDbProblem(result, tbody, cols, label) {
    if (result.unavailable) {
      messageRow(tbody, cols, "Database tidak tersedia", "Pastikan PostgreSQL berjalan dan DATABASE_URL benar.");
    } else {
      messageRow(tbody, cols, "Gagal memuat " + label, "HTTP " + result.failed);
    }
  }

  async function loadPositions() {
    const r = await fetchDb("/api/positions?open=true&limit=100");
    if (r.unauthorized) {
      return;
    }
    if (!r.data) {
      showDbProblem(r, els.positionsBody, 6, "posisi");
      return;
    }
    renderRows(
      els.positionsBody,
      6,
      r.data.items.map(function (p) {
        return [
          [p.symbol],
          [p.side],
          [formatNumber(p.qty, 6), "num"],
          [formatNumber(p.entry_price, 2), "num"],
          [p.stop_price === null ? "-" : formatNumber(p.stop_price, 2), "num"],
          [p.closed_at === null ? "Terbuka" : "Tertutup"],
        ];
      }),
      "Tidak ada posisi terbuka",
      "Belum ada posisi terbuka di database."
    );
  }

  async function loadTrades() {
    const r = await fetchDb("/api/trades?limit=100");
    if (r.unauthorized) {
      return;
    }
    if (!r.data) {
      showDbProblem(r, els.tradesBody, 7, "log trade");
      return;
    }
    renderRows(
      els.tradesBody,
      7,
      r.data.items.map(function (o) {
        return [
          [formatUnixUtc(o.created_at)],
          [o.symbol],
          [o.side],
          [o.order_type],
          [o.price === null ? "-" : formatNumber(o.price, 2), "num"],
          [formatNumber(o.qty, 6), "num"],
          [o.status],
        ];
      }),
      "Belum ada log trade tersimpan",
      "Log eksekusi tidak direkayasa di frontend."
    );
  }

  async function loadPnl() {
    const r = await fetchDb("/api/pnl");
    if (r.unauthorized) {
      return;
    }
    if (!r.data) {
      els.pnlList.hidden = true;
      els.pnlEmpty.hidden = false;
      els.pnlEmptyTitle.textContent = r.unavailable
        ? "Database tidak tersedia"
        : "Gagal memuat PnL (HTTP " + r.failed + ")";
      els.pnlEmptyDesc.textContent = "Tidak ada angka sintetis yang ditampilkan.";
      return;
    }
    const p = r.data;
    els.pnlRealized.textContent = formatUsdt(p.realized_pnl);
    els.pnlFees.textContent = formatUsdt(p.fees);
    els.pnlClosed.textContent = String(p.closed_positions);
    els.pnlWins.textContent = String(p.wins);
    els.pnlOpen.textContent = String(p.open_positions);
    els.pnlEmpty.hidden = true;
    els.pnlList.hidden = false;
  }

  function loadDbViews() {
    return Promise.all([loadPositions(), loadTrades(), loadPnl()]).catch(function () {
      // Kegagalan jaringan pada panel DB tidak boleh mengganggu panel risiko.
    });
  }

  function renderState(data) {
    state.csrfToken = typeof data.csrf_token === "string" ? data.csrf_token : "";

    const modeUpper = typeof data.mode === "string" ? data.mode.toUpperCase() : "TIDAK DIKETAHUI";
    const isLive = data.live_trading === true;
    els.headerPair.textContent = data.symbol + " / " + data.timeframe;
    setTag(els.headerMode, els.headerModeText, isLive ? "danger" : "warn", modeUpper);

    els.metaOperator.textContent = data.username || "-";
    els.metaChecked.textContent = formatUnixUtc(data.checked_at);

    els.cfgMode.textContent = modeUpper;
    els.cfgLive.textContent = isLive ? "YA (LIVE)" : "Tidak";
    els.cfgCapital.textContent =
      data.bot_capital === null || data.bot_capital === undefined
        ? "Seluruh ekuitas akun"
        : formatUsdt(data.bot_capital);

    if (data.risk) {
      els.cfgRiskTrade.textContent = formatPercent(data.risk.risk_per_trade);
      els.cfgDailyLoss.textContent = formatPercent(data.risk.max_daily_loss);
      els.cfgMaxDd.textContent = formatPercent(data.risk.max_total_drawdown);
      els.cfgMaxPos.textContent = String(data.risk.max_open_positions);
      els.cfgFee.textContent = formatPercent(data.risk.fee_rate);
    }

    if (data.strategy) {
      els.cfgEma.textContent = data.strategy.ema_fast + " / " + data.strategy.ema_slow;
      els.cfgSl.textContent = formatPercent(data.strategy.stop_loss_pct);
      els.cfgAge.textContent = data.strategy.max_data_age_intervals + " interval";
    }

    els.intDb.textContent = data.db_connected ? "Terhubung" : "Belum terhubung";
    loadDbViews();

    if (data.state_available && data.risk_state) {
      const rs = data.risk_state;
      els.metricStartEquity.textContent = formatUsdt(rs.start_equity);
      els.metricBaseline.textContent =
        rs.account_baseline === null || rs.account_baseline === undefined
          ? "Tidak dipakai"
          : formatUsdt(rs.account_baseline);
      if (els.metaStateCapital) {
        els.metaStateCapital.textContent =
          rs.bot_capital === null || rs.bot_capital === undefined
            ? "Tidak diset"
            : formatUsdt(rs.bot_capital);
      }

      if (rs.killed) {
        els.riskPanel.setAttribute("data-state", "danger");
        setTag(els.riskBadge, els.riskBadgeText, "danger", "KILL AKTIF");
        els.metricKilled.textContent = "AKTIF";
        els.riskMessage.className = "posture-message posture-message--danger";
        els.riskMessage.textContent =
          "Kill switch sudah aktif pada file state risiko. Seluruh entry baru diblokir dan posisi terbuka ditutup (Action::Flatten) pada bar berikutnya hingga di-reset manual pada host.";
        els.intState.textContent = "Terbaca (killed=true)";
        state.canKill = false;
        els.killHint.textContent = "Kill switch sudah aktif; tidak ada endpoint un-kill lewat web.";
      } else {
        els.riskPanel.setAttribute("data-state", "ok");
        setTag(els.riskBadge, els.riskBadgeText, "ok", "AMAN");
        els.metricKilled.textContent = "NONAKTIF";
        els.riskMessage.className = "posture-message";
        els.riskMessage.textContent =
          "State risiko terbaca normal. Kill switch akan memblokir entry baru dan menutup posisi terbuka (Action::Flatten) pada bar berikutnya.";
        els.intState.textContent = "Terbaca (valid)";
        state.canKill = true;
        els.killHint.textContent = "Konfirmasi dua langkah diperlukan sebelum menulis killed = true.";
      }
    } else {
      els.riskPanel.setAttribute("data-state", "warn");
      const label = data.state_status === "missing" ? "STATE KOSONG" : "STATE TIDAK VALID";
      setTag(els.riskBadge, els.riskBadgeText, "warn", label);
      els.metricKilled.textContent = "TIDAK TERSEDIA";
      els.metricStartEquity.textContent = "-";
      els.metricBaseline.textContent = "-";
      if (els.metaStateCapital) {
        els.metaStateCapital.textContent = "-";
      }
      els.riskMessage.className = "posture-message posture-message--warn";
      els.riskMessage.textContent =
        data.state_message || "File state risiko belum tersedia atau tidak dapat dibaca.";
      els.intState.textContent =
        data.state_status === "missing" ? "Belum tersedia" : "Ditolak / tidak valid";
      state.canKill = false;
      els.killHint.textContent =
        "Kill switch dinonaktifkan sampai file state valid tersedia (dashboard tidak mengarang ekuitas).";
    }

    els.openKillBtn.disabled = !state.canKill;
  }

  async function loadState(announceRefresh, preserveBanner) {
    els.refreshBtn.disabled = true;
    if (announceRefresh) {
      setBanner("", "Memuat ulang status risiko dari server lokal...");
    }

    try {
      const response = await fetch("/api/state", {
        method: "GET",
        credentials: "same-origin",
        headers: { Accept: "application/json" },
      });

      if (response.status === 401) {
        await response.text().catch(function () {});
        window.location.assign("/login");
        return;
      }

      if (!response.ok) {
        setBanner("danger", "Gagal memuat status dashboard (HTTP " + response.status + ").");
        els.riskPanel.setAttribute("data-state", "danger");
        setTag(els.riskBadge, els.riskBadgeText, "danger", "ERROR API");
        els.openKillBtn.disabled = true;
        return;
      }

      const data = await response.json();
      renderState(data);
      if (announceRefresh) {
        setBanner("ok", "Status risiko berhasil diperbarui.");
      } else if (!preserveBanner) {
        setBanner("", "");
      }
    } catch (_err) {
      setBanner("danger", "Tidak dapat terhubung ke API lokal dashboard.");
      els.riskPanel.setAttribute("data-state", "danger");
      setTag(els.riskBadge, els.riskBadgeText, "danger", "TERPUTUS");
      els.openKillBtn.disabled = true;
    } finally {
      els.refreshBtn.disabled = false;
    }
  }

  function updateKillConfirmButton() {
    const typedOk = els.killInput.value.trim() === "KILL";
    const checkedOk = els.killCheck.checked === true;
    els.killConfirmBtn.disabled = !(typedOk && checkedOk);
  }

  function showKillError(message) {
    if (!message) {
      els.killError.textContent = "";
      els.killError.hidden = true;
      els.killInput.removeAttribute("aria-invalid");
      els.killInput.removeAttribute("aria-describedby");
      els.killCheck.removeAttribute("aria-invalid");
      els.killCheck.removeAttribute("aria-describedby");
      return;
    }
    els.killError.textContent = message;
    els.killError.hidden = false;
    els.killInput.setAttribute("aria-invalid", "true");
    els.killInput.setAttribute("aria-describedby", "kill-dialog-error");
    els.killCheck.setAttribute("aria-invalid", "true");
    els.killCheck.setAttribute("aria-describedby", "kill-dialog-error");
  }

  function openKillDialog() {
    if (!state.canKill || !els.killDialog) {
      return;
    }
    state.lastFocusedBeforeDialog = document.activeElement;
    els.killInput.value = "";
    els.killCheck.checked = false;
    els.killConfirmBtn.disabled = true;
    showKillError("");
    els.killDialog.showModal();
    els.killInput.focus();
  }

  function closeKillDialog() {
    if (els.killDialog && els.killDialog.open) {
      els.killDialog.close();
    }
  }

  async function submitKill(event) {
    event.preventDefault();
    showKillError("");

    if (els.killInput.value.trim() !== "KILL" || !els.killCheck.checked) {
      showKillError("Ketik KILL dan centang kotak konfirmasi terlebih dahulu.");
      return;
    }

    els.killConfirmBtn.disabled = true;
    els.killCancelBtn.disabled = true;
    els.killConfirmBtn.textContent = "Mengaktifkan...";

    try {
      const response = await fetch("/api/kill", {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "Content-Type": "application/json",
          "X-CSRF-Token": state.csrfToken,
        },
        body: JSON.stringify({ confirm: true }),
      });

      if (response.status === 401) {
        await response.text().catch(function () {});
        window.location.assign("/login");
        return;
      }

      if (!response.ok) {
        let message = "Kill switch gagal diaktifkan (HTTP " + response.status + ").";
        try {
          const errData = await response.json();
          if (errData && typeof errData.error === "string") {
            message = errData.error;
          }
        } catch (_err) {
          // Abaikan body error non-JSON.
        }
        showKillError(message);
        updateKillConfirmButton();
        return;
      }

      await response.text().catch(function () {});
      state.suppressDialogFocusRestore = true;
      closeKillDialog();
      setBanner(
        "danger",
        "Kill switch berhasil diaktifkan (killed = true ditulis secara atomik). Posisi terbuka akan ditutup (Action::Flatten) pada bar berikutnya."
      );
      await loadState(false, true);
      els.refreshBtn.focus();
    } catch (_err) {
      showKillError("Gagal menghubungi server dashboard saat mengirim kill switch.");
      updateKillConfirmButton();
    } finally {
      els.killCancelBtn.disabled = false;
      els.killConfirmBtn.textContent = "Aktifkan Kill Switch";
    }
  }

  async function handleLogout() {
    els.logoutBtn.disabled = true;
    try {
      const response = await fetch("/api/logout", {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "Content-Type": "application/json",
          "X-CSRF-Token": state.csrfToken,
        },
        body: JSON.stringify({}),
      });
      await response.text().catch(function () {});
      if (response.ok || response.status === 401) {
        window.location.assign("/login");
        return;
      }
      setBanner(
        "danger",
        "Gagal keluar (HTTP " + response.status + "). Sesi masih aktif; coba lagi."
      );
    } catch (_err) {
      setBanner(
        "danger",
        "Gagal menghubungi server saat keluar. Sesi mungkin masih aktif; coba lagi."
      );
    } finally {
      els.logoutBtn.disabled = false;
    }
  }

  function bindTablist(container, onActivate) {
    const tabs = Array.prototype.slice.call(container.querySelectorAll('[role="tab"]'));
    function activate(targetTab, focusTab) {
      tabs.forEach(function (tab) {
        const selected = tab === targetTab;
        tab.setAttribute("aria-selected", selected ? "true" : "false");
        tab.setAttribute("tabindex", selected ? "0" : "-1");
      });
      if (focusTab) {
        targetTab.focus();
      }
      onActivate(targetTab);
    }

    tabs.forEach(function (tab, index) {
      tab.addEventListener("click", function () {
        activate(tab, false);
      });
      tab.addEventListener("keydown", function (event) {
        let nextIndex = -1;
        if (event.key === "ArrowRight") {
          nextIndex = (index + 1) % tabs.length;
        } else if (event.key === "ArrowLeft") {
          nextIndex = (index - 1 + tabs.length) % tabs.length;
        } else if (event.key === "Home") {
          nextIndex = 0;
        } else if (event.key === "End") {
          nextIndex = tabs.length - 1;
        }
        if (nextIndex >= 0) {
          event.preventDefault();
          activate(tabs[nextIndex], true);
        }
      });
    });
  }

  // Bind tablists
  const chartTablist = document.querySelector('[aria-label="Tampilan grafik"]');
  if (chartTablist) {
    bindTablist(chartTablist, function (tab) {
      const mode = tab.getAttribute("data-chart-mode") || "ohlc";
      const panel = byId("chart-panel");
      if (panel) {
        panel.setAttribute("aria-labelledby", tab.id);
      }
      if (window.BybitChartAdapter) {
        window.BybitChartAdapter.setMode(mode);
      }
    });
  }

  const ledgerTablist = document.querySelector('[aria-label="Tabel aktivitas"]');
  if (ledgerTablist) {
    bindTablist(ledgerTablist, function (tab) {
      const targetId = tab.getAttribute("aria-controls");
      const positionsPanel = byId("panel-positions");
      const tradesPanel = byId("panel-trades");
      if (positionsPanel) {
        positionsPanel.hidden = targetId !== "panel-positions";
      }
      if (tradesPanel) {
        tradesPanel.hidden = targetId !== "panel-trades";
      }
    });
  }

  // Bind controls
  els.refreshBtn.addEventListener("click", function () {
    loadState(true);
  });
  els.openKillBtn.addEventListener("click", openKillDialog);
  els.logoutBtn.addEventListener("click", handleLogout);
  els.killInput.addEventListener("input", updateKillConfirmButton);
  els.killCheck.addEventListener("change", updateKillConfirmButton);
  els.killCancelBtn.addEventListener("click", closeKillDialog);
  els.killForm.addEventListener("submit", submitKill);

  if (els.killDialog) {
    els.killDialog.addEventListener("close", function () {
      const opener = state.lastFocusedBeforeDialog;
      state.lastFocusedBeforeDialog = null;
      if (state.suppressDialogFocusRestore) {
        state.suppressDialogFocusRestore = false;
        return;
      }
      if (opener && typeof opener.focus === "function" && !opener.disabled) {
        opener.focus();
      } else if (els.refreshBtn) {
        els.refreshBtn.focus();
      }
    });
  }

  loadState(false);
})();

(function () {
  "use strict";

  /**
   * Hook adapter offline-safe untuk TradingView Lightweight Charts.
   * Tidak memuat script CDN. Bila bundel lokal `window.LightweightCharts` tersedia
   * dan data PostgreSQL sudah dikirim, panggil `mount()` lalu `setData()`.
   */
  const CHART_COPY = {
    ohlc: {
      title: "Data OHLC & EMA belum tersedia",
      desc: "Menunggu integrasi PostgreSQL/Docker dan migrasi sqlx Fase 2 untuk memuat histori candle secara langsung. Tidak ada data simulasi yang ditampilkan.",
    },
    equity: {
      title: "Kurva ekuitas belum tersedia",
      desc: "Menunggu integrasi PostgreSQL/Docker dan migrasi sqlx Fase 2 untuk merekam snapshot ekuitas berkala. Tidak ada angka drawdown sintetis yang ditampilkan.",
    },
  };

  let activeChart = null;
  let activeSeries = null;
  let activeMode = "ohlc";

  function hasLocalLibrary() {
    return (
      typeof window.LightweightCharts === "object" &&
      window.LightweightCharts !== null &&
      typeof window.LightweightCharts.createChart === "function"
    );
  }

  function updateEmptyCopy(mode) {
    const titleEl = document.getElementById("chart-empty-title");
    const descEl = document.getElementById("chart-empty-desc");
    const statusEl = document.getElementById("chart-adapter-status");
    const copy = CHART_COPY[mode] || CHART_COPY.ohlc;

    if (titleEl) {
      titleEl.textContent = copy.title;
    }
    if (descEl) {
      descEl.textContent = copy.desc;
    }
    if (statusEl) {
      statusEl.textContent = hasLocalLibrary()
        ? "Adapter grafik: bundel lokal Lightweight Charts terdeteksi, menunggu data histori dari PostgreSQL."
        : "Adapter grafik: mode offline aktif, menunggu bundel lokal Lightweight Charts.";
    }
  }

  function destroy() {
    if (activeChart && typeof activeChart.remove === "function") {
      activeChart.remove();
    }
    activeChart = null;
    activeSeries = null;
  }

  function mount(containerEl, mode) {
    activeMode = mode === "equity" ? "equity" : "ohlc";
    updateEmptyCopy(activeMode);

    if (!containerEl || !hasLocalLibrary()) {
      return false;
    }

    destroy();
    activeChart = window.LightweightCharts.createChart(containerEl, {
      layout: {
        background: { color: "#020617" },
        textColor: "#e2e8f0",
      },
      grid: {
        vertLines: { color: "#243045" },
        horzLines: { color: "#243045" },
      },
      timeScale: { borderColor: "#64748b" },
      rightPriceScale: { borderColor: "#64748b" },
    });

    if (activeMode === "ohlc" && typeof activeChart.addCandlestickSeries === "function") {
      activeSeries = activeChart.addCandlestickSeries({
        upColor: "#22c55e",
        downColor: "#ef4444",
        borderVisible: true,
        wickUpColor: "#22c55e",
        wickDownColor: "#ef4444",
      });
    } else if (typeof activeChart.addLineSeries === "function") {
      activeSeries = activeChart.addLineSeries({
        color: "#22c55e",
        lineWidth: 2,
      });
    }
    return activeSeries !== null;
  }

  function setData(points) {
    const emptyEl = document.getElementById("chart-empty");
    if (!Array.isArray(points) || points.length === 0) {
      if (emptyEl) {
        emptyEl.hidden = false;
      }
      return false;
    }
    if (!activeSeries) {
      const mountEl = document.getElementById("chart-mount");
      if (!mount(mountEl, activeMode)) {
        return false;
      }
    }
    activeSeries.setData(points);
    if (emptyEl) {
      emptyEl.hidden = true;
    }
    return true;
  }

  function setMode(mode) {
    activeMode = mode === "equity" ? "equity" : "ohlc";
    destroy();
    const emptyEl = document.getElementById("chart-empty");
    if (emptyEl) {
      emptyEl.hidden = false;
    }
    updateEmptyCopy(activeMode);
  }

  window.BybitChartAdapter = {
    isLibraryLoaded: hasLocalLibrary,
    mount: mount,
    setData: setData,
    setMode: setMode,
    destroy: destroy,
  };
})();

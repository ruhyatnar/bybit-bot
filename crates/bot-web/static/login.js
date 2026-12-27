(function () {
  "use strict";

  const form = document.getElementById("login-form");
  const usernameInput = document.getElementById("username");
  const passwordInput = document.getElementById("password");
  const errorBox = document.getElementById("login-error");
  const submitBtn = document.getElementById("login-submit");

  if (!form || !usernameInput || !passwordInput || !errorBox || !submitBtn) {
    return;
  }

  function showError(message, focusTarget) {
    errorBox.textContent = message;
    errorBox.hidden = false;
    usernameInput.setAttribute("aria-invalid", "true");
    usernameInput.setAttribute("aria-describedby", "login-error");
    passwordInput.setAttribute("aria-invalid", "true");
    passwordInput.setAttribute("aria-describedby", "login-error");
    if (focusTarget) {
      focusTarget.focus();
    }
  }

  function clearError() {
    errorBox.textContent = "";
    errorBox.hidden = true;
    usernameInput.removeAttribute("aria-invalid");
    usernameInput.removeAttribute("aria-describedby");
    passwordInput.removeAttribute("aria-invalid");
    passwordInput.removeAttribute("aria-describedby");
  }

  form.addEventListener("submit", async function (event) {
    event.preventDefault();
    clearError();

    const username = usernameInput.value.trim();
    const password = passwordInput.value;

    if (!username || !password) {
      const target = !username ? usernameInput : passwordInput;
      showError("Isi nama pengguna dan kata sandi terlebih dahulu.", target);
      return;
    }

    submitBtn.disabled = true;
    submitBtn.textContent = "Memeriksa...";

    try {
      const response = await fetch("/api/login", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ username: username, password: password }),
        credentials: "same-origin",
      });

      if (response.ok) {
        await response.text().catch(function () {});
        window.location.assign("/");
        return;
      }

      let message = "Gagal masuk. Periksa kembali kredensial Anda.";
      try {
        const data = await response.json();
        if (data && typeof data.error === "string") {
          message = data.error;
        }
      } catch (_err) {
        // Gunakan pesan aman bawaan bila body bukan JSON.
      }
      showError(message);
      passwordInput.value = "";
      passwordInput.focus();
    } catch (_err) {
      showError("Server dashboard tidak dapat dijangkau. Pastikan layanan aktif.");
    } finally {
      submitBtn.disabled = false;
      submitBtn.textContent = "Masuk ke dashboard";
    }
  });
})();

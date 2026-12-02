// Sheen Studio front end. It never invents JSON: every call proxies to
// `sheen <cmd> --json` through sheen-service and renders what comes back.
const token = new URLSearchParams(location.search).get("token") || "";
const headers = () => ({ "X-Sheen-Token": token, "Content-Type": "application/json" });
const $ = (id) => document.getElementById(id);
const log = (t) => { $("log").textContent = typeof t === "string" ? t : JSON.stringify(t, null, 2); };

async function call(path, options = {}) {
  const res = await fetch(`${path}?token=${encodeURIComponent(token)}`, {
    ...options,
    headers: { ...headers(), ...(options.headers || {}) },
  });
  return res.json();
}

let selected = null;
let planParams = [];

async function loadEffects() {
  try {
    const data = await call("/api/effects");
    const list = $("effects");
    list.innerHTML = "";
    const effects = data.effects || [];
    effects.forEach((e) => {
      const li = document.createElement("li");
      li.textContent = `${e.id} — ${e.name || ""} [${e.graph || ""}]`;
      li.onclick = () => selectEffect(e.id, li);
      list.appendChild(li);
    });
    $("status").textContent = `ok · ${effects.length} packs`;
  } catch (err) {
    $("status").textContent = "连接失败";
    log(`加载失败: ${err}`);
  }
}

async function selectEffect(id, li) {
  selected = id;
  [...$("effects").children].forEach((c) => c.classList.remove("sel"));
  if (li) li.classList.add("sel");
  ["preview", "run", "save", "check"].forEach((b) => { $(b).disabled = false; });
  $("hint").textContent = `已选 ${id}`;
  try {
    const plan = await call(`/api/effects/${encodeURIComponent(id)}`);
    planParams = (plan.effect && plan.effect.params) || plan.params || [];
    renderForm(planParams);
    log(plan);
  } catch (err) {
    log(`读取 plan 失败: ${err}`);
  }
}

// Build one control per declared parameter, driven purely by the schema.
function renderForm(params) {
  const form = $("form");
  form.innerHTML = "";
  if (!params.length) {
    form.innerHTML = '<p class="muted">该效果没有可调参数。</p>';
    return;
  }
  params.forEach((p) => {
    const key = p.key;
    const kind = (p.kind && p.kind.type) || "float";
    const label = p.label || key;
    const row = document.createElement("div");
    row.className = "prow";
    const lab = document.createElement("label");
    lab.textContent = `${label} (${kind})`;
    row.appendChild(lab);

    let input;
    if (kind === "float" && typeof p.kind.min === "number" && typeof p.kind.max === "number") {
      input = document.createElement("input");
      input.type = "range";
      input.min = p.kind.min; input.max = p.kind.max; input.step = "0.01";
      input.value = p.default ?? p.kind.min;
      const out = document.createElement("span");
      out.className = "val";
      out.textContent = input.value;
      input.oninput = () => { out.textContent = input.value; };
      row.appendChild(input); row.appendChild(out);
    } else if (kind === "bool") {
      input = document.createElement("input");
      input.type = "checkbox";
      input.checked = !!p.default;
      row.appendChild(input);
    } else if (kind === "enum") {
      input = document.createElement("select");
      (p.kind.options || []).forEach((opt) => {
        const o = document.createElement("option");
        o.value = opt; o.textContent = opt;
        if (opt === p.default) o.selected = true;
        input.appendChild(o);
      });
      row.appendChild(input);
    } else {
      // int, color, and anything else: a text box holding the current default.
      input = document.createElement("input");
      input.type = "text";
      input.value = Array.isArray(p.default) ? p.default.join(",") : (p.default ?? "");
      row.appendChild(input);
    }
    input.dataset.key = key;
    input.dataset.kind = kind;
    form.appendChild(row);
  });
}

function collectParams() {
  const params = {};
  $("form").querySelectorAll("input[data-key], select[data-key]").forEach((el) => {
    const key = el.dataset.key;
    const kind = el.dataset.kind;
    if (kind === "bool") params[key] = el.checked;
    else if (kind === "float" || kind === "int") params[key] = Number(el.value);
    else if (kind === "enum") params[key] = el.value;
    else {
      // color and any multi-value field: keep the comma string as typed. The CLI
      // parses `--param tint=0.25,0.6,1.0,1.0`; sending a JSON array would reach
      // the backend as "[0.25,0.6,...]" and fail (this broke previewing `spectrum`).
      params[key] = el.value.trim();
    }
  });
  return params;
}

$("preview").onclick = async () => {
  if (!selected) return;
  log("previewing…");
  try {
    const data = await call("/api/preview", { method: "POST", body: JSON.stringify({ id: selected, params: collectParams() }) });
    log(data);
    if (data.ok) $("frame").src = `/api/frame?token=${encodeURIComponent(token)}&t=${Date.now()}`;
  } catch (err) { log(`预览失败 ${err}`); }
};

$("run").onclick = async () => {
  if (!selected) return;
  const placement = $("placement").value;
  log(`running ${selected} (${placement})…`);
  try {
    const data = await call("/api/run", { method: "POST", body: JSON.stringify({ id: selected, seconds: 2, placement }) });
    log(data);
  } catch (err) { log(`运行失败 ${err}`); }
};

$("save").onclick = async () => {
  if (!selected) return;
  try {
    const data = await call("/api/save", { method: "POST", body: JSON.stringify({ id: selected, params: collectParams() }) });
    log(data.ok ? `已保存 ${selected} 默认值（check 通过）` : data);
  } catch (err) { log(`保存失败 ${err}`); }
};

$("check").onclick = async () => {
  if (!selected) return;
  try {
    const data = await call("/api/check", { method: "POST", body: JSON.stringify({ id: selected }) });
    log(data);
  } catch (err) { log(`校验失败 ${err}`); }
};

$("generate").onclick = async () => {
  const prompt = $("prompt").value.trim();
  if (!prompt) return;
  try {
    const data = await call("/api/generate", { method: "POST", body: JSON.stringify({ prompt }) });
    log(data);
  } catch (err) { log(`生成失败 ${err}`); }
};

loadEffects();
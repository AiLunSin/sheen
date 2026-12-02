import { useCallback, useEffect, useState } from "react";

type ParamKind = {
  type?: string;
  min?: number;
  max?: number;
  options?: string[];
};

type Param = {
  key: string;
  label?: string;
  kind?: ParamKind;
  default?: unknown;
};

type Effect = {
  id: string;
  name?: string;
  description?: string;
  graph?: string;
};

type LlmSettings = {
  base_url: string;
  model: string;
  has_key: boolean;
};

type Page = "work" | "settings";

declare global {
  interface Window {
    __TAURI__?: {
      core: {
        invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
      };
    };
  }
}

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const tauri = window.__TAURI__;
  if (!tauri?.core?.invoke) {
    throw new Error("Tauri IPC 不可用（请通过 sheen-studio 运行）");
  }
  return tauri.core.invoke<T>(cmd, args);
}

type Values = Record<string, unknown>;

function asText(value: unknown): string {
  if (Array.isArray(value)) {
    return value.join(",");
  }
  return value == null ? "" : String(value);
}

function ParamField({
  param,
  value,
  onChange,
}: {
  param: Param;
  value: unknown;
  onChange: (value: unknown) => void;
}) {
  const kind = param.kind?.type ?? "float";
  const label = param.label ?? param.key;

  if (kind === "float" && typeof param.kind?.min === "number" && typeof param.kind?.max === "number") {
    const current = typeof value === "number" ? value : Number(param.default ?? param.kind.min);
    return (
      <div className="prow">
        <header>
          <span>{label}</span>
          <span>{current.toFixed(2)}</span>
        </header>
        <input
          type="range"
          min={param.kind.min}
          max={param.kind.max}
          step={0.01}
          value={current}
          onChange={(event) => onChange(Number(event.target.value))}
        />
      </div>
    );
  }

  if (kind === "bool") {
    return (
      <div className="prow">
        <header>
          <span>{label}</span>
          <span>{kind}</span>
        </header>
        <input
          type="checkbox"
          checked={Boolean(value)}
          onChange={(event) => onChange(event.target.checked)}
        />
      </div>
    );
  }

  if (kind === "enum") {
    return (
      <div className="prow">
        <header>
          <span>{label}</span>
          <span>{kind}</span>
        </header>
        <select value={asText(value)} onChange={(event) => onChange(event.target.value)}>
          {(param.kind?.options ?? []).map((option) => (
            <option key={option} value={option}>
              {option}
            </option>
          ))}
        </select>
      </div>
    );
  }

  return (
    <div className="prow">
      <header>
        <span>{label}</span>
        <span>{kind}</span>
      </header>
      <input
        type="text"
        value={asText(value)}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  );
}

function SettingsPage({ onLog }: { onLog: (value: unknown) => void }) {
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [hasKey, setHasKey] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("加载中…");

  const load = useCallback(async () => {
    try {
      const data = await invoke<LlmSettings>("llm_settings");
      setBaseUrl(data.base_url);
      setModel(data.model);
      setHasKey(data.has_key);
      setMessage(data.has_key ? "已配置 API Key（存于 Windows 凭据管理器）" : "尚未配置 API Key");
    } catch (error) {
      setMessage(String(error));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const save = async () => {
    setBusy(true);
    try {
      const data = await invoke<LlmSettings>("save_llm_settings", {
        baseUrl,
        model,
        apiKey: apiKey.trim() === "" ? null : apiKey.trim(),
      });
      setHasKey(data.has_key);
      setApiKey("");
      setMessage("已保存：Base URL/Model 写入配置文件，API Key 写入 Windows 凭据管理器。");
      onLog(data);
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  };

  const clearKey = async () => {
    try {
      const data = await invoke<LlmSettings>("clear_llm_key");
      setHasKey(data.has_key);
      setMessage("已清除 API Key");
      onLog(data);
    } catch (error) {
      setMessage(String(error));
    }
  };

  const test = async () => {
    setBusy(true);
    setMessage("测试中…");
    try {
      const data = await invoke<{ ok: boolean; reply?: string; error?: string }>("test_llm_connection");
      setMessage(data.ok ? `连接成功：${data.reply ?? "ok"}` : `连接失败：${data.error ?? "unknown"}`);
      onLog(data);
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <main className="layout settings-layout">
      <section className="col">
        <h2>LLM 设置</h2>
        <p className="muted">用于“自然语言生成”。API Key 只写入 Windows 凭据管理器，不写入配置文件。</p>

        <div className="field">
          <label htmlFor="base-url">Base URL</label>
          <input
            id="base-url"
            type="text"
            value={baseUrl}
            onChange={(event) => setBaseUrl(event.target.value)}
            placeholder="https://api.openai.com/v1"
          />
        </div>

        <div className="field">
          <label htmlFor="model">Model</label>
          <input
            id="model"
            type="text"
            value={model}
            onChange={(event) => setModel(event.target.value)}
            placeholder="gpt-4o-mini"
          />
        </div>

        <div className="field">
          <label htmlFor="api-key">API Key {hasKey ? "（已保存，留空则不修改）" : ""}</label>
          <input
            id="api-key"
            type="password"
            value={apiKey}
            onChange={(event) => setApiKey(event.target.value)}
            placeholder={hasKey ? "••••••••" : "sk-..."}
          />
        </div>

        <div className="row">
          <button className="primary" disabled={busy} onClick={() => void save()}>
            保存
          </button>
          <button disabled={busy || !hasKey} onClick={() => void test()}>
            测试连接
          </button>
          <button disabled={busy || !hasKey} onClick={() => void clearKey()}>
            清除 Key
          </button>
        </div>

        <p className="settings-message">{message}</p>
      </section>
    </main>
  );
}

export default function App() {
  const [page, setPage] = useState<Page>("work");
  const [status, setStatus] = useState("connecting…");
  const [effects, setEffects] = useState<Effect[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [params, setParams] = useState<Param[]>([]);
  const [values, setValues] = useState<Values>({});
  const [placement, setPlacement] = useState("above_windows");
  const [frame, setFrame] = useState<string | null>(null);
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [logText, setLogText] = useState("就绪。");

  const log = useCallback((value: unknown) => {
    setLogText(typeof value === "string" ? value : JSON.stringify(value, null, 2));
  }, []);

  const refresh = useCallback(async () => {
    setStatus("loading…");
    try {
      const data = await invoke<{ effects?: Effect[] }>("list_effects");
      setEffects(data.effects ?? []);
      setStatus(`ok · ${data.effects?.length ?? 0} packs`);
    } catch (error) {
      setStatus("连接失败");
      log(String(error));
    }
  }, [log]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const select = async (id: string) => {
    setSelected(id);
    setFrame(null);
    try {
      const plan = await invoke<{ effect?: { params?: Param[] }; params?: Param[] }>("plan_effect", { id });
      const list = plan.effect?.params ?? plan.params ?? [];
      setParams(list);
      setValues(Object.fromEntries(list.map((item) => [item.key, item.default])));
      log(plan);
    } catch (error) {
      log(String(error));
    }
  };

  const preview = async () => {
    if (!selected) return;
    setBusy(true);
    log("previewing…");
    try {
      const result = await invoke<{ ok?: boolean }>("preview_effect", {
        id: selected,
        params: values,
        size: "1280x720",
      });
      log(result);
      if (result.ok) {
        setFrame(await invoke<string>("frame_png"));
      }
    } catch (error) {
      log(String(error));
    } finally {
      setBusy(false);
    }
  };

  const runOverlay = async () => {
    if (!selected) return;
    log(`running ${selected} (${placement})…`);
    try {
      log(await invoke("run_effect", { id: selected, seconds: 2, placement, params: values }));
    } catch (error) {
      log(String(error));
    }
  };

  const saveDefaults = async () => {
    if (!selected) return;
    try {
      const result = await invoke<{ ok?: boolean }>("save_effect", { id: selected, params: values });
      log(result.ok ? `已保存 ${selected} 默认值（check 通过）` : result);
    } catch (error) {
      log(String(error));
    }
  };

  const check = async () => {
    if (!selected) return;
    try {
      log(await invoke("check_effect", { id: selected }));
    } catch (error) {
      log(String(error));
    }
  };

  const generate = async () => {
    if (!prompt.trim()) return;
    log("generating…");
    try {
      log(await invoke("generate_effect", { prompt: prompt.trim() }));
    } catch (error) {
      log(String(error));
    }
  };

  return (
    <div className="app">
      <header className="topbar">
        <h1>Sheen Studio</h1>
        <span className="status">{status}</span>
        <nav className="nav">
          <button className={page === "work" ? "active" : undefined} onClick={() => setPage("work")}>
            工作
          </button>
          <button className={page === "settings" ? "active" : undefined} onClick={() => setPage("settings")}>
            设置
          </button>
        </nav>
      </header>

      {page === "settings" ? (
        <SettingsPage onLog={log} />
      ) : (
        <main className="layout">
          <section className="col">
            <h2>效果包</h2>
            <ul className="effects">
              {effects.map((effect) => (
                <li
                  key={effect.id}
                  className={effect.id === selected ? "sel" : undefined}
                  onClick={() => void select(effect.id)}
                >
                  <span className="name">{effect.name ?? effect.id}</span>
                  <span className="meta">
                    {effect.id} · {effect.graph ?? ""}
                  </span>
                </li>
              ))}
              {effects.length === 0 && <li className="muted">没有可用效果。</li>}
            </ul>

            <div className="field">
              <label htmlFor="placement">层级 placement</label>
              <select id="placement" value={placement} onChange={(event) => setPlacement(event.target.value)}>
                <option value="above_windows">窗口之上 (above_windows)</option>
                <option value="below_windows">窗口之下 (below_windows · 近似)</option>
                <option value="icon_above">图标之上 (icon_above · 近似)</option>
                <option value="icon_below">图标之下 (icon_below · 近似)</option>
              </select>
            </div>

            <div className="row">
              <button className="primary" disabled={!selected || busy} onClick={() => void preview()}>
                预览
              </button>
              <button disabled={!selected} onClick={() => void runOverlay()}>
                运行 2s
              </button>
            </div>
            <p className="muted">“运行 2s”会在桌面额外创建一个全屏叠加窗口，2 秒后自动结束。</p>

            <div className="generate">
              <h2>自然语言生成</h2>
              <textarea
                placeholder="例如：梦幻泡泡，缓慢漂浮、带彩虹折射"
                value={prompt}
                onChange={(event) => setPrompt(event.target.value)}
              />
              <button onClick={() => void generate()}>生成</button>
              <p className="muted">需要先在“设置”页配置 LLM；未配置会如实提示。</p>
            </div>
          </section>

          <section className="col">
            <h2>参数</h2>
            {params.length === 0 && <p className="muted">先选择一个效果。</p>}
            {params.map((param) => (
              <ParamField
                key={param.key}
                param={param}
                value={values[param.key]}
                onChange={(next) => setValues((prev) => ({ ...prev, [param.key]: next }))}
              />
            ))}
            <div className="row" style={{ marginTop: 12 }}>
              <button disabled={!selected} onClick={() => void saveDefaults()}>
                保存默认值
              </button>
              <button disabled={!selected} onClick={() => void check()}>
                校验
              </button>
            </div>
          </section>

          <section className="col">
            <h2>预览</h2>
            <div className="preview-wrap">
              {frame ? <img src={frame} alt="preview" /> : <p className="muted">选择效果后点击“预览”。</p>}
            </div>
            <pre className="log">{logText}</pre>
          </section>
        </main>
      )}
    </div>
  );
}
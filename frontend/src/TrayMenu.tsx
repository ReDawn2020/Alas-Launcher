// 明石源 Fluent 风格托盘菜单（?view=tray）；监听器安装后向 Rust 确认就绪。
import { useEffect, useRef, useState, type ComponentType } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  Eye16Regular,
  Home16Regular,
  Play16Filled,
  PlayMultiple16Filled,
  Power20Regular,
  Stop16Regular,
} from "@fluentui/react-icons";
import { command, getContext, native } from "./bridge";
import { translator, type Key } from "./i18n";
import type { LauncherSettings } from "./types";
import styles from "./trayMenu.module.css";

const items: { id: string; key: Key; icon: ComponentType }[] = [
  { id: "home", key: "home", icon: Home16Regular },
  { id: "toggle", key: "toggle_home", icon: Eye16Regular },
];

const staggerLabels = {
  independent: "stagger_independent",
  idle: "stagger_idle",
  waiting: "stagger_waiting",
  running: "stagger_running",
  exempt: "stagger_exempt",
} as const;

interface InstanceInfo {
  name: string;
  status: string;
  stagger?: keyof typeof staggerLabels;
}

interface TrayView {
  locale: string;
  reducedMotion: boolean;
  instances: InstanceInfo[];
  opening?: boolean;
}

export function TrayMenu() {
  const menu = useRef<HTMLElement>(null);
  const [locale, setLocale] = useState("zh-CN");
  const [motion, setMotion] = useState(true);
  const [instances, setInstances] = useState<InstanceInfo[]>([]);
  const [opened, setOpened] = useState(0);
  const [input, setInput] = useState<"pointer" | "keyboard">("pointer");
  const t = translator(locale);

  useEffect(() => {
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
    let disposed = false;
    let receivedDisplay = false;
    let unlisten: (() => void) | undefined;
    const apply = (view: TrayView) => {
      if (disposed) return;
      setLocale(view.locale);
      document.documentElement.lang = view.locale;
      setMotion(!view.reducedMotion);
      setInstances(view.instances);
    };
    const prepare = async () => {
      if (native) {
        unlisten = await listen<TrayView>("tray-menu://show", (event) => {
          receivedDisplay = true;
          apply(event.payload);
          if (event.payload.opening) {
            setInput("pointer");
            setOpened((value) => value + 1);
          }
        });
        if (disposed) { unlisten(); return; }
        const initial = await command<TrayView>("tray_menu_ready");
        if (!receivedDisplay) apply(initial);
      } else {
        const context = await getContext();
        const settings = await command<LauncherSettings>("settings_get");
        apply({ locale: context.locale, reducedMotion: settings.reducedMotion, instances: [] });
      }
    };
    void prepare().catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    menu.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
  }, [opened]);

  useEffect(() => {
    // 原生获焦或缓存移除当前项时补焦；已有菜单焦点不抢回首页。
    if (!menu.current?.contains(document.activeElement)) {
      menu.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    }
  }, [instances]);

  useEffect(() => {
    const restoreFocus = () => {
      if (!menu.current?.contains(document.activeElement)) {
        menu.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
      }
    };
    window.addEventListener("focus", restoreFocus);
    return () => window.removeEventListener("focus", restoreFocus);
  }, []);

  useEffect(() => {
    const block = (event: MouseEvent) => event.preventDefault();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        void command("tray_menu_hide").catch(() => {});
        return;
      }
      if (["Enter", " "].includes(event.key)) {
        setInput("keyboard");
        return;
      }
      if (!["ArrowDown", "ArrowUp", "Home", "End", "Tab"].includes(event.key)) return;
      setInput("keyboard");
      const entries = Array.from(menu.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []);
      if (!entries.length) return;
      event.preventDefault();
      const current = entries.indexOf(document.activeElement as HTMLButtonElement);
      const backward = event.key === "ArrowUp" || (event.key === "Tab" && event.shiftKey);
      const next = event.key === "Home" ? 0 : event.key === "End" ? entries.length - 1
        : (current + (backward ? -1 : 1) + entries.length) % entries.length;
      entries[next].focus();
      entries[next].scrollIntoView?.({ block: "nearest" });
    };
    document.addEventListener("contextmenu", block);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("contextmenu", block);
      window.removeEventListener("keydown", onKey);
    };
  }, []);

  const run = (id: string) => {
    void command("tray_menu_action", { id }).catch(() => {});
  };

  return (
    <nav
      ref={menu}
      key={opened}
      className={styles.menu}
      role="menu"
      aria-label="ALAS++"
      data-motion={motion ? "on" : "off"}
      data-input={input}
      data-tray-menu
      onPointerMove={() => setInput("pointer")}
      onPointerDown={() => setInput("pointer")}
      style={motion ? undefined : { animation: "none" }}
    >
      {items.map((item) => {
        const Icon = item.icon;
        return (
          <button
            key={item.id}
            data-action={item.id}
            type="button"
            role="menuitem"
            className={styles.item}
            onClick={() => run(item.id)}
          >
            <span className={styles.itemIcon} aria-hidden="true">
              <Icon />
            </span>
            <span>{t(item.key)}</span>
          </button>
        );
      })}
      {instances.length > 0 && (
        <>
          <div className={styles.separator} role="separator" />
          <div className={styles.instances} role="group">
          {instances.map((instance) => {
            const running = instance.status === "running";
            return (
              <button
                key={instance.name}
                type="button"
                role="menuitem"
                className={styles.item}
                title={instance.name}
                onClick={() => run(`scheduler:${running ? "stop" : "start"}:${instance.name}`)}
              >
                <span className={styles.itemIcon} aria-hidden="true" data-running={running}>
                  {running ? <Play16Filled /> : <Stop16Regular />}
                </span>
                <span className={styles.instanceName}>{instance.name}</span>
                <span className={styles.status} data-running={running}>
                  {t(running && instance.stagger ? staggerLabels[instance.stagger] :
                    running ? "scheduler_running" : "scheduler_stopped")}
                </span>
              </button>
            );
          })}
          </div>
          <div className={styles.separator} role="separator" />
          <button
            type="button"
            role="menuitem"
            className={styles.item}
            onClick={() => run("scheduler:start-all")}
          >
            <span className={styles.itemIcon} aria-hidden="true">
              <PlayMultiple16Filled />
            </span>
            <span>{t("scheduler_start_all")}</span>
          </button>
          <button
            type="button"
            role="menuitem"
            className={styles.item}
            onClick={() => run("scheduler:stop-all")}
          >
            <span className={styles.itemIcon} aria-hidden="true">
              <Stop16Regular />
            </span>
            <span>{t("scheduler_stop_all")}</span>
          </button>
        </>
      )}
      <div className={styles.separator} role="separator" />
      <button
        type="button"
        role="menuitem"
        className={styles.item}
        onClick={() => run("quit")}
      >
        <span className={styles.itemIcon} aria-hidden="true">
          <Power20Regular />
        </span>
        <span>{t("quit")}</span>
      </button>
    </nav>
  );
}

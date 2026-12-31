import type { LauncherSettings } from "./types";

/** Keep the settings IPC payload limited to the supported contract. */
export function resolveSettings(value?: Partial<LauncherSettings> | null): LauncherSettings {
  return {
    launchOnStartup: value?.launchOnStartup ?? false,
    autoStartService: value?.autoStartService ?? false,
    skipRepositoryUpdate: value?.skipRepositoryUpdate ?? false,
    skipLauncherCheck: value?.skipLauncherCheck ?? false,
    buildFrontend: value?.buildFrontend ?? false,
    keepWebviewOnTray: value?.keepWebviewOnTray ?? false,
    reducedMotion: value?.reducedMotion ?? false,
    disableBackgroundVideo: value?.disableBackgroundVideo ?? false,
    preventSleep: value?.preventSleep ?? false,
    audioEnabled: value?.audioEnabled ?? false,
    systemNotifications: value?.systemNotifications ?? true,
    language: value?.language ?? null,
    accentColor: value?.accentColor ?? null,
    customBackgroundImage: value?.customBackgroundImage ?? null,
    customBackgroundVideo: value?.customBackgroundVideo ?? null,
    downloadSource: value?.downloadSource ?? "auto",
    pythonSource: value?.pythonSource ?? "auto",
    nodejsSource: value?.nodejsSource ?? "auto",
    pypiSource: value?.pypiSource ?? "auto",
    useProxy: value?.useProxy ?? false,
    proxy: value?.proxy ?? null,
  };
}

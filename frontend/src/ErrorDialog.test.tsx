import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { FluentProvider, webLightTheme } from "@fluentui/react-components";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ErrorDialog } from "./ErrorDialog";
import { subscribeLogArchiveProgress } from "./bridge";

vi.mock("./bridge", () => ({ subscribeLogArchiveProgress: vi.fn() }));
const subscribe = vi.mocked(subscribeLogArchiveProgress);

type ProgressListener = Parameters<typeof subscribeLogArchiveProgress>[0];

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

const dialogProps = () => ({
  title: "Download failed",
  log: "Error details",
  hint: "Download logs for troubleshooting",
  downloadLabel: "Download logs",
  packingLabel: "Packing",
  closeLabel: "Close",
  onDownload: vi.fn<() => Promise<boolean>>().mockResolvedValue(true),
  onClose: vi.fn(),
});
const mount = (props = dialogProps()) => render(
  <FluentProvider theme={webLightTheme}>
    <ErrorDialog {...props} />
  </FluentProvider>,
);

beforeEach(() => {
  subscribe.mockReset();
  vi.stubGlobal("matchMedia", vi.fn().mockReturnValue({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
  }));
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("ErrorDialog log archive subscription", () => {
  it("cleans up settled subscriptions on every unmount without accumulating listeners on reopen", async () => {
    const listeners = new Set<ProgressListener>();
    const unlisteners: ReturnType<typeof vi.fn>[] = [];
    subscribe.mockImplementation(async (receive) => {
      listeners.add(receive);
      const unlisten = vi.fn(() => { listeners.delete(receive); });
      unlisteners.push(unlisten);
      return unlisten;
    });

    for (let cycle = 0; cycle < 2; cycle++) {
      const download = deferred<boolean>();
      const props = dialogProps();
      props.onDownload.mockReturnValue(download.promise);
      const view = mount(props);
      await act(async () => {});
      expect(listeners.size).toBe(1);
      expect(unlisteners[cycle]).not.toHaveBeenCalled();

      const downloadButton = screen.getByRole("button", { name: "Download logs" });
      fireEvent.click(downloadButton);
      expect(props.onDownload).toHaveBeenCalledTimes(1);
      expect(downloadButton).toHaveProperty("disabled", true);
      act(() => listeners.forEach((receive) => receive({ done: 1, total: 4 })));
      expect(screen.getByText("Packing 25%")).toBeTruthy();
      expect(screen.getByRole("progressbar")).toBeTruthy();
      await act(async () => { download.resolve(true); });
      expect(downloadButton).toHaveProperty("disabled", false);
      expect(screen.queryByRole("progressbar")).toBeNull();

      view.unmount();
      expect(unlisteners[cycle]).toHaveBeenCalledTimes(1);
      expect(listeners.size).toBe(0);
    }
    expect(subscribe).toHaveBeenCalledTimes(2);
  });

  it("immediately cleans up a subscription that resolves after unmount", async () => {
    const subscription = deferred<() => void>();
    const unlisten = vi.fn();
    subscribe.mockReturnValue(subscription.promise);
    const view = mount();
    expect(subscribe).toHaveBeenCalledTimes(1);
    view.unmount();
    expect(unlisten).not.toHaveBeenCalled();

    await act(async () => { subscription.resolve(unlisten); });
    expect(unlisten).toHaveBeenCalledTimes(1);
    cleanup();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("handles subscription rejection without an unhandled rejection and keeps downloads usable", async () => {
    const subscription = deferred<() => void>();
    subscribe.mockReturnValue(subscription.promise);
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    try {
      const props = dialogProps();
      const view = mount(props);
      await act(async () => {
        subscription.reject(new Error("Progress subscription failed"));
        // Allow native unhandled-rejection reporting to run before asserting.
        await new Promise<void>((resolve) => setTimeout(resolve, 0));
      });
      expect(unhandled).not.toHaveBeenCalled();
      expect(screen.getByRole("alertdialog")).toBeTruthy();
      const downloadButton = screen.getByRole("button", { name: "Download logs" });
      await act(async () => { fireEvent.click(downloadButton); });
      expect(props.onDownload).toHaveBeenCalledTimes(1);
      expect(downloadButton).toHaveProperty("disabled", false);
      expect(() => view.unmount()).not.toThrow();
    } finally {
      process.off("unhandledRejection", unhandled);
    }
  });
});

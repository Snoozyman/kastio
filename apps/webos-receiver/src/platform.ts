// SPDX-License-Identifier: GPL-3.0-or-later

// What differs between the TVs the receiver runs on: LG webOS, Samsung Tizen,
// or a desktop browser for testing. Detected at runtime, never by version.

/** What the receiver needs from the TV it runs on. */
export interface Platform {
  /** The name the phone shows for this TV. */
  readonly name: string;
  /** The launch parameters the app was opened with, still raw. */
  launchParams(): unknown;
  /** Calls `handler` with the new parameters when a cast reaches the open app. */
  onRelaunch(handler: (raw: unknown) => void): void;
  /** True for the remote's Back key. */
  isBack(keyCode: number): boolean;
  /** Closes the app; the TV returns to what it showed before. */
  exit(): void;
}

interface PalmSystemLike {
  launchParams?: string;
}

/** One entry of a Tizen app control's data. */
export interface AppControlData {
  key: string;
  value: string[];
}

interface TizenLike {
  application: {
    getCurrentApplication(): {
      exit(): void;
      getRequestedAppControl(): { appControl: { data: AppControlData[] } } | null;
    };
  };
}

/** webOS remote's Back key. */
const WEBOS_BACK = 461;
/** Tizen remote's Back (Return) key; it, OK and the arrows need no registration. */
const TIZEN_BACK = 10009;

/**
 * The launch parameters in a Tizen app control. A launch from the remote
 * WebSocket API puts its `metaTag` under `PAYLOAD`, as JSON whose `values` is
 * the tag; other launchers may pass the parameters there directly.
 */
export function tizenPayload(data: AppControlData[] | undefined): unknown {
  const raw = data?.find((d) => d.key === "PAYLOAD")?.value?.[0];
  if (typeof raw !== "string") return null;
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return raw;
  }
  const values = (value as { values?: unknown } | null)?.values;
  return values === undefined ? value : values;
}

function webos(palm: PalmSystemLike): Platform {
  return {
    name: "LG TV",
    launchParams: () => palm.launchParams,
    onRelaunch: (handler) => document.addEventListener("webOSRelaunch", (e) => handler((e as CustomEvent).detail)),
    isBack: (keyCode) => keyCode === WEBOS_BACK,
    exit: () => window.close(),
  };
}

function tizen(api: TizenLike): Platform {
  const app = () => api.application.getCurrentApplication();
  const params = () => {
    try {
      return tizenPayload(app().getRequestedAppControl()?.appControl.data);
    } catch {
      return null;
    }
  };
  return {
    name: "Samsung TV",
    launchParams: params,
    onRelaunch: (handler) => window.addEventListener("appcontrol", () => handler(params())),
    isBack: (keyCode) => keyCode === TIZEN_BACK,
    exit: () => {
      try {
        app().exit();
      } catch {
        window.close();
      }
    },
  };
}

/** A desktop browser: parameters come from the query string. */
function browser(): Platform {
  return {
    name: "Browser",
    launchParams: () => Object.fromEntries(new URLSearchParams(location.search)),
    onRelaunch: () => {},
    isBack: (keyCode) => keyCode === WEBOS_BACK || keyCode === TIZEN_BACK || keyCode === 27,
    exit: () => window.close(),
  };
}

export function detect(): Platform {
  const global = window as unknown as { PalmSystem?: PalmSystemLike; tizen?: TizenLike };
  if (global.tizen?.application) return tizen(global.tizen);
  if (global.PalmSystem) return webos(global.PalmSystem);
  return browser();
}

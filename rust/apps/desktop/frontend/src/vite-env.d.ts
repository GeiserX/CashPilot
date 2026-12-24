// Vite resolves CSS side-effect imports at build time.
declare module "*.css";

// The commands in ../permissions/local.toml, put in by vite.config.ts.
declare const __READY_COMMANDS__: string[];

// What Tauri puts into every window it opens.
interface Window {
  __TAURI_INTERNALS__: {
    invoke(command: string, args?: Record<string, unknown>): Promise<any>;
    transformCallback(callback: (message: any) => void, once?: boolean): number;
  };
}

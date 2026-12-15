import { settingsModule } from "./settings-loading";

export const settingsDialog = settingsModule(() =>
  import("./settings-dialog").then((m) => m.SettingsDialog),
);

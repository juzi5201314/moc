import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "streamdown/styles.css";
import "./index.css";
import { App } from "./App";
import { AccessGate } from "./components/access-gate";
import { initI18n, t } from "./lib/i18n";
import { initialAccess } from "./protocol/client";

const root = document.getElementById("root");
if (!root) throw new Error(t("main.no_root"));

const app = createRoot(root);
void Promise.all([initialAccess(), initI18n()]).then(([access]) => {
  app.render(
    <StrictMode>
      <AccessGate initial={access}>
        <App />
      </AccessGate>
    </StrictMode>,
  );
});

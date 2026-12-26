import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "streamdown/styles.css";
import "./index.css";
import { App } from "./App";
import { AccessGate } from "./components/access-gate";
import { ErrorBoundary } from "./components/common/error-boundary";
import { initI18n } from "./lib/i18n";
import { initialAccess } from "./protocol/client";

const root = document.getElementById("root");
if (!root) throw new Error("index.html is missing #root.");

const app = createRoot(root);
void Promise.all([
  initialAccess(),
  initI18n().catch((error) => {
    console.error("Failed to load i18n dictionary:", error);
  }),
]).then(([access]) => {
  app.render(
    <StrictMode>
      <ErrorBoundary variant="page" scope="root" allowRetry={false}>
        <AccessGate initial={access}>
          <App />
        </AccessGate>
      </ErrorBoundary>
    </StrictMode>,
  );
});

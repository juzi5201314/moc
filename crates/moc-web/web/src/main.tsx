import { lazy, StrictMode, Suspense } from "react";
import { createRoot } from "react-dom/client";
import "streamdown/styles.css";
import "./index.css";
import { AccessGate } from "./components/access-gate";
import { initI18n } from "./lib/i18n";
import { initialAccess } from "./protocol/client";

const App = lazy(() => import("./App").then((module) => ({ default: module.App })));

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
      <AccessGate initial={access}>
        <Suspense fallback={null}>
          <App />
        </Suspense>
      </AccessGate>
    </StrictMode>,
  );
});

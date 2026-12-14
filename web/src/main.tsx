import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import init from "./pkg/glassdb";
import App from "./App";
import "./styles.css";

// Load and instantiate the Rust engine before the first render.
await init();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);

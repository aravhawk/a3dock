import React from "react";
import ReactDOM from "react-dom/client";
import "./styles.css";
import App from "./App";
import { APP_NAME } from "./cloud";

document.title = APP_NAME;

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

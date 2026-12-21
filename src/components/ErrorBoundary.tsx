import { Component, type ErrorInfo, type ReactNode } from "react";

interface Props {
  children: ReactNode;
}

interface State {
  error: Error | null;
  stack: string;
}

/**
 * Last-resort boundary: React unmounts the whole tree on an uncaught render
 * error, which used to leave the window completely blank with no clue. Show
 * the error instead so it can be reported and fixed.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null, stack: "" };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    const stack = `${error.stack ?? ""}\n\n${info.componentStack ?? ""}`.trim();
    this.setState({ stack });
    // Surface it in the webview console as well.
    console.error("Relay UI crashed:", error, info.componentStack);
  }

  render() {
    const { error, stack } = this.state;
    if (!error) return this.props.children;
    return (
      <div className="crash-screen">
        <div className="crash-card">
          <h1>界面渲染出错 / UI crashed</h1>
          <p className="crash-message">{error.message || String(error)}</p>
          <pre className="crash-stack">{stack}</pre>
          <div className="crash-actions">
            <button
              type="button"
              className="btn primary"
              onClick={() => window.location.reload()}
            >
              重新加载 / Reload
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => {
                void navigator.clipboard?.writeText(
                  `${error.message}\n\n${stack}`,
                );
              }}
            >
              复制错误 / Copy
            </button>
          </div>
        </div>
      </div>
    );
  }
}

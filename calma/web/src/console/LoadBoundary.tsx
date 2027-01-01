import { Component } from "react";
import type { ReactNode } from "react";

/** A lazy chunk can fail to load, for example after the server was updated. */
export class LoadBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  override state = { failed: false };

  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }

  override render(): ReactNode {
    return this.state.failed ? (
      <p role="alert" className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-800">
        This screen could not be loaded. Reload the page.
      </p>
    ) : (
      this.props.children
    );
  }
}

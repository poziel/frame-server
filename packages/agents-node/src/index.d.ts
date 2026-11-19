/** Trusted application settings for the Frame Server child process. */
export interface AgentHostOptions {
  /** Explicit binary path or command on PATH. Defaults to frame-agent-server. */
  executable?: string;
  /** Host-owned JSON configuration path. */
  configPath?: string;
  /** Separate diagnostic output. It can contain provider details. */
  onStderr?: (chunk: string) => void;
}

/** An owned Frame Server process and a Frame-compatible JSONL transport. */
export class AgentHost {
  private constructor();

  /** Starts the host process. Providers connect upon explicit protocol requests. */
  static start(options?: AgentHostOptions): Promise<AgentHost>;

  /** Resolves with the process exit code after closing its output streams. */
  readonly completion: Promise<number | null>;

  /** Writes an existing JSONL chunk verbatim. Include the terminating newline. */
  write(chunk: string): Promise<void>;

  /** Observes UTF-8 chunks. Buffer to a newline before parsing JSON. */
  subscribe(listener: (chunk: string) => void): () => void;

  /** Closes stdin, drains output, and waits for the process to exit. */
  dispose(): Promise<void>;
}

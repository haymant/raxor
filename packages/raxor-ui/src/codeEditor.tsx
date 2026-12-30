import React, { useEffect, useRef } from "react";
import { EditorView, basicSetup } from "codemirror";
import { Compartment, EditorState } from "@codemirror/state";
import { json } from "@codemirror/lang-json";
import { python } from "@codemirror/lang-python";
import { javascript } from "@codemirror/lang-javascript";
import { StreamLanguage } from "@codemirror/language";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { rust } from "@codemirror/legacy-modes/mode/rust";
import { css } from "@codemirror/legacy-modes/mode/css";
import { xml } from "@codemirror/legacy-modes/mode/xml";
import { yaml } from "@codemirror/legacy-modes/mode/yaml";
import { toml } from "@codemirror/legacy-modes/mode/toml";
import { sql } from "@codemirror/legacy-modes/mode/sql";
import { diff } from "@codemirror/legacy-modes/mode/diff";
import { go } from "@codemirror/legacy-modes/mode/go";

/** CodeMirror 6 editor themed from --rx-* variables, so it follows
 *  the global light/dark theme (LI 2026-12-26: code textareas were
 *  light in dark mode). Used for every code/JSON/script field. */
export const rxCodeTheme = EditorView.theme({
  "&": {
    backgroundColor: "var(--rx-bg)",
    color: "var(--rx-text)",
    fontSize: "12px",
    border: "1px solid var(--rx-border)",
    borderRadius: "9px",
  },
  "&.cm-focused": { outline: "2px solid var(--rx-accent)", outlineOffset: "0" },
  ".cm-content": {
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
    caretColor: "var(--rx-text)",
    padding: "8px 0",
  },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--rx-text)" },
  ".cm-gutters": {
    backgroundColor: "var(--rx-surface)",
    color: "var(--rx-muted)",
    borderRight: "1px solid var(--rx-border)",
    borderRadius: "9px 0 0 9px",
  },
  ".cm-activeLine": { backgroundColor: "var(--rx-surface)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--rx-surface)" },
  ".cm-selectionBackground, &.cm-focused .cm-selectionBackground": {
    backgroundColor: "color-mix(in srgb, var(--rx-accent) 30%, transparent)",
  },
  ".cm-scroller": { overflow: "auto" },
});

function languageExtension(language: string) {
  switch (language) {
    case "json": return json();
    case "python": return python();
    case "typescript": case "javascript": return javascript({ typescript: true });
    case "bash": case "shell": return StreamLanguage.define(shell);
    case "rust": return StreamLanguage.define(rust);
    case "css": return StreamLanguage.define(css);
    case "xml": case "html": return StreamLanguage.define(xml);
    case "yaml": return StreamLanguage.define(yaml);
    case "toml": return StreamLanguage.define(toml);
    case "sql": return StreamLanguage.define((sql as any)());
    case "diff": return StreamLanguage.define(diff);
    case "go": return StreamLanguage.define(go);
    case "markdown": return StreamLanguage.define(yaml);
    default: return [];
  }
}

export function CodeEditor({ value, onChange, onBlur, language = "json",
  ariaLabel, rows = 8, placeholder, onView }: {
  value: string;
  onChange: (value: string) => void;
  onBlur?: () => void;
  language?: string;
  ariaLabel: string;
  rows?: number;
  placeholder?: string;
  onView?: (view: EditorView) => void;
}) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const changeRef = useRef(onChange);
  changeRef.current = onChange;
  const blurRef = useRef(onBlur);
  blurRef.current = onBlur;
  const langCompartment = useRef(new Compartment());

  useEffect(() => {
    if (!hostRef.current || viewRef.current) return;
    const view = new EditorView({
      parent: hostRef.current,
      state: EditorState.create({
        doc: value,
        extensions: [
          basicSetup,
          rxCodeTheme,
          langCompartment.current.of(languageExtension(language)),
          EditorView.lineWrapping,
          EditorView.contentAttributes.of({
            "aria-label": ariaLabel,
            ...(placeholder ? { "data-placeholder": placeholder } : {}),
          }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              changeRef.current(update.state.doc.toString());
            }
            if (update.focusChanged && !update.view.hasFocus) {
              blurRef.current?.();
            }
          }),
        ],
      }),
    });
    viewRef.current = view;
    onView?.(view);
    return () => { view.destroy(); viewRef.current = null; };
    // Mount once; value/language sync below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const current = view.state.doc.toString();
    if (current !== value) {
      view.dispatch({
        changes: { from: 0, to: current.length, insert: value },
      });
    }
  }, [value]);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: langCompartment.current.reconfigure(
        languageExtension(language)),
    });
  }, [language]);

  return (
    <div ref={hostRef} className="rx-code-editor" data-slot="code-editor"
      data-language={language}
      style={{ height: `${Math.max(3, rows) * 18 + 16}px` }} />
  );
}

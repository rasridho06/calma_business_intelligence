// CodeMirror 6 wrapper of the Query Console (Spec 04 FR-1, FR-4, FR-5, FR-8, NFR-5).
import { useEffect, useImperativeHandle, useRef } from "react";
import type { Ref } from "react";

import { autocompletion } from "@codemirror/autocomplete";
import { indentWithTab } from "@codemirror/commands";
import { sql } from "@codemirror/lang-sql";
import type { SQLDialect } from "@codemirror/lang-sql";
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { Compartment, EditorState, Prec, StateEffect, StateField } from "@codemirror/state";
import { Decoration, EditorView, keymap } from "@codemirror/view";
import type { DecorationSet } from "@codemirror/view";
import { tags } from "@lezer/highlight";
import { basicSetup } from "codemirror";

import type { completionConfig } from "./sqlText.ts";

export interface SqlEditorHandle {
  selection(): { from: number; to: number };
  insert(text: string): void;
  /** Mark the line and the token at `offset` until the text changes; `null` removes the mark. */
  markError(offset: number | null): void;
}

const setError = StateEffect.define<number | null>();

const errorMark = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(marks, tr) {
    if (tr.docChanged) {
      marks = Decoration.none;
    }
    for (const effect of tr.effects) {
      if (!effect.is(setError)) {
        continue;
      }
      if (effect.value === null) {
        marks = Decoration.none;
        continue;
      }
      const offset = Math.min(effect.value, tr.state.doc.length);
      const line = tr.state.doc.lineAt(offset);
      const word = /^\w+/.exec(line.text.slice(offset - line.from))?.[0].length ?? 1;
      const end = Math.min(line.to, offset + word);
      marks = Decoration.set([
        Decoration.line({ class: "cm-errorLine" }).range(line.from),
        ...(end > offset ? [Decoration.mark({ class: "cm-errorToken" }).range(offset, end)] : []),
      ]);
    }
    return marks;
  },
  provide: (field) => EditorView.decorations.from(field),
});

const theme = [
  EditorView.theme(
    {
      "&": { backgroundColor: "#0f172a", color: "#e2e8f0", fontSize: "13px", borderRadius: "6px" },
      ".cm-scroller": { fontFamily: "ui-monospace, monospace", minHeight: "10rem", maxHeight: "24rem" },
      ".cm-content": { caretColor: "#fff" },
      ".cm-cursor": { borderLeftColor: "#fff" },
      ".cm-gutters": { backgroundColor: "#0f172a", color: "#94a3b8", border: "none" },
      ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "#1e293b66" },
      "&.cm-focused .cm-selectionBackground, .cm-selectionBackground": { backgroundColor: "#334155" },
      ".cm-errorLine": { backgroundColor: "#450a0a" },
      ".cm-errorToken": { textDecoration: "underline wavy #f87171" },
      ".cm-tooltip": { backgroundColor: "#fff", color: "#0f172a", border: "1px solid #cbd5e1" },
      ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "#e0e7ff", color: "#0f172a" },
    },
    { dark: true },
  ),
  syntaxHighlighting(
    HighlightStyle.define([
      { tag: tags.keyword, color: "#a5b4fc" },
      { tag: [tags.string, tags.special(tags.string)], color: "#86efac" },
      { tag: [tags.number, tags.bool, tags.null], color: "#fcd34d" },
      { tag: tags.comment, color: "#94a3b8" },
      { tag: tags.typeName, color: "#7dd3fc" },
    ]),
  ),
];

function language(dialect: SQLDialect, completion: ReturnType<typeof completionConfig>) {
  const { columns, ...config } = completion;
  return [
    sql({ dialect, ...config, upperCaseKeywords: true }),
    dialect.language.data.of({ autocomplete: columns }),
  ];
}

export function SqlEditor({
  ref,
  value,
  dialect,
  completion,
  onChange,
  onSelection,
  onRun,
  onSave,
}: {
  ref: Ref<SqlEditorHandle>;
  value: string;
  dialect: SQLDialect;
  completion: ReturnType<typeof completionConfig>;
  onChange: (value: string) => void;
  onSelection: (hasSelection: boolean) => void;
  onRun: () => void;
  onSave?: () => void;
}): React.JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const languageSlot = useRef(new Compartment());
  // The view lives as long as the component; callbacks are read through a ref.
  const handlers = useRef({ onChange, onSelection, onRun, onSave });
  handlers.current = { onChange, onSelection, onRun, onSave };

  useEffect(() => {
    const created = new EditorView({
      parent: host.current as HTMLDivElement,
      state: EditorState.create({
        doc: value,
        extensions: [
          Prec.highest(
            // `Mod` is only Cmd on a Mac, and the help text says Ctrl.
            keymap.of([
              ...["Mod-Enter", "Ctrl-Enter"].map((key) => ({
                key,
                run: () => {
                  handlers.current.onRun();
                  return true;
                },
              })),
              ...["Mod-s", "Ctrl-s"].map((key) => ({
                key,
                run: () => {
                  handlers.current.onSave?.();
                  return true;
                },
              })),
            ]),
          ),
          basicSetup,
          // The default type icons render as empty boxes with common system fonts.
          autocompletion({ icons: false }),
          keymap.of([indentWithTab]),
          languageSlot.current.of(language(dialect, completion)),
          theme,
          errorMark,
          EditorView.contentAttributes.of({ "aria-label": "SQL query", "aria-describedby": "sql-editor-help" }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) {
              handlers.current.onChange(update.state.doc.toString());
            }
            if (update.selectionSet || update.docChanged) {
              const { from, to } = update.state.selection.main;
              handlers.current.onSelection(update.state.sliceDoc(from, to).trim() !== "");
            }
          }),
        ],
      }),
    });
    view.current = created;
    return () => {
      created.destroy();
      view.current = null;
    };
    // `value` is the initial text only. The editor owns the text afterwards, so a
    // late render can never overwrite typing; give it a `key` to load another draft.
  }, []);

  useEffect(() => {
    view.current?.dispatch({ effects: languageSlot.current.reconfigure(language(dialect, completion)) });
  }, [dialect, completion]);

  useImperativeHandle(ref, () => ({
    selection: () => {
      const range = view.current?.state.selection.main;
      return { from: range?.from ?? 0, to: range?.to ?? 0 };
    },
    insert: (text) => {
      const current = view.current;
      if (current !== null) {
        current.dispatch(current.state.replaceSelection(text));
        current.focus();
      }
    },
    markError: (offset) => view.current?.dispatch({ effects: setError.of(offset) }),
  }));

  return <div ref={host} className="min-w-0" />;
}

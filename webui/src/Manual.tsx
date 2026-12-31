import { Actions } from "./ui";
import { Printer } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { request, server } from "./api";

// Gehört zur Serverversion und ändert sich nicht, solange die Seite offen ist
let stored = "";
export type Part = { id: string; title: string; chapter: string; text: string };
async function fetched() {
  if (server) stored ||= (await request<{ html: string }>("manual")).html;
  return stored;
}
let sections: Part[] | undefined;
/** Die Abschnitte für die Suche. In der Demo gibt es kein Handbuch. */
export const manual = async () => (sections ??= split(await fetched()));
// Ein Abschnitt reicht von einer Überschrift bis zur nächsten
function split(html: string): Part[] {
  const list: Part[] = [];
  let chapter = "";
  for (const e of new DOMParser().parseFromString(html, "text/html").body
    .children) {
    const title = e.textContent ?? "";
    if (/^H[2-4]$/.test(e.tagName)) {
      if (e.tagName === "H2") chapter = title;
      list.push({ id: e.id, title, chapter, text: "" });
    } else if (list.length) {
      // Zellen und Listenpunkte stehen im HTML ohne Leerzeichen nebeneinander
      const cells = [...e.querySelectorAll("th, td, li")];
      list[list.length - 1].text +=
        " " +
        (cells.length ? cells.map((c) => c.textContent).join(" ") : title);
    }
  }
  return list;
}
export function findParts(parts: Part[], q: string) {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  const hits = (text: string) => {
    const t = text.toLowerCase();
    return words.every((w) => t.includes(w));
  };
  return parts
    .filter((p) => hits(p.title + " " + p.text))
    .sort((a, b) => Number(hits(b.title)) - Number(hits(a.title)))
    .map((p) => {
      const text = p.text.replace(/\s+/g, " ").trim();
      const at = Math.max(0, text.toLowerCase().indexOf(words[0]) - 30);
      return {
        ...p,
        text: (at ? "… " : "") + text.slice(at, at + 90) + " …",
      };
    });
}
export default function Manual({ at }: { at: string }) {
  const [html, show] = useState(stored),
    [error, fail] = useState(""),
    [q, query] = useState(""),
    [chapter, reach] = useState("");
  const page = useRef<HTMLElement>(null);
  useEffect(() => {
    fetched().then(show, (e: Error) => fail(e.message));
  }, []);
  const parts = useMemo(() => split(html), [html]);
  const jump = (id: string) =>
    page.current?.querySelector("#" + CSS.escape(id))?.scrollIntoView();
  useEffect(() => {
    if (html && at) jump(at);
  }, [html, at]);
  // Kapitel, das oben im Text steht
  const follow = () => {
    const box = page.current!;
    const top = box.getBoundingClientRect().top + 40;
    let id = "";
    for (const h of box.querySelectorAll("h2")) {
      if (h.getBoundingClientRect().top > top) break;
      id = h.id;
    }
    reach(id);
  };
  const content = useMemo(
    () => <div dangerouslySetInnerHTML={{ __html: html }} />,
    [html],
  );
  const chapters = parts.filter((p) => p.title === p.chapter);
  const results = q.trim() ? findParts(parts, q) : undefined;
  const link = (id: string) => ({
    href: "#Handbuch/" + id,
    // Dieselbe Adresse noch einmal löst kein hashchange aus
    onClick: () => jump(id),
  });
  return (
    <section className="panel list manual">
      <Actions>
        {html && (
          <>
            <button onClick={() => print()}>
              <Printer /> Drucken
            </button>
          </>
        )}
      </Actions>
      {!html ? (
        <p role={error ? "alert" : undefined}>
          {error ||
            (server
              ? "Wird geladen …"
              : "Das Handbuch liefert der Backup-Server. In der Demo fehlt es.")}
        </p>
      ) : (
        <div className="book">
          <div className="contents" role="navigation" aria-label="Kapitel">
            <input
              type="search"
              aria-label="Handbuch durchsuchen"
              placeholder="Handbuch durchsuchen …"
              value={q}
              onChange={(e) => query(e.target.value)}
            />
            {results
              ? results.map((p) => (
                  <a key={p.id} {...link(p.id)}>
                    {p.title}
                    <small>{p.text}</small>
                  </a>
                ))
              : chapters.map((p) => (
                  <a
                    key={p.id}
                    aria-current={
                      p.id === (chapter || chapters[0].id) ? "true" : undefined
                    }
                    {...link(p.id)}
                  >
                    {p.title}
                  </a>
                ))}
            {results && !results.length && <p>Keine Treffer.</p>}
          </div>
          <article
            ref={page}
            tabIndex={0}
            aria-label="Handbuch"
            onScroll={follow}
            onClick={(e) => {
              const a = (e.target as Element).closest("a");
              if (a && a.hash === location.hash)
                jump(decodeURIComponent(a.hash).split("/")[1]);
            }}
          >
            {content}
          </article>
        </div>
      )}
    </section>
  );
}

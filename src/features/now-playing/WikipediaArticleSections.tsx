import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ContextArticleSection } from '../../types/aria';

type WikipediaArticleSectionsProps = {
  sections: ContextArticleSection[];
  headingLabel?: string;
  defaultExpanded?: boolean;
};

function splitParagraphs(content: string): string[] {
  return content
    .split(/\n+/)
    .map((p) => p.trim())
    .filter(Boolean);
}

function countDisclosurePanels(sections: ContextArticleSection[]): number {
  let count = 0;
  for (const section of sections) {
    count += 1;
    count += section.subsections.length;
  }
  return count;
}

function DeepSectionBlocks({
  section,
  depth,
}: {
  section: ContextArticleSection;
  depth: number;
}) {
  const paragraphs = splitParagraphs(section.content);
  return (
    <div
      className={
        depth > 0
          ? 'player-pane__wiki-deep-block player-pane__wiki-deep-block--indented'
          : 'player-pane__wiki-deep-block'
      }
    >
      <p className="player-pane__wiki-subhead">{section.title}</p>
      {paragraphs.length > 0 && (
        <div className="player-pane__note-paragraphs">
          {paragraphs.map((paragraph, index) => (
            <p className="player-pane__note-text" key={index}>
              {paragraph}
            </p>
          ))}
        </div>
      )}
      {section.subsections.map((child, index) => (
        <DeepSectionBlocks
          depth={depth + 1}
          key={`${child.title}:${index}`}
          section={child}
        />
      ))}
    </div>
  );
}

function SectionParagraphs({ content }: { content: string }) {
  const paragraphs = splitParagraphs(content);
  if (paragraphs.length === 0) {
    return null;
  }
  return (
    <div className="player-pane__note-paragraphs">
      {paragraphs.map((paragraph, index) => (
        <p className="player-pane__note-text" key={index}>
          {paragraph}
        </p>
      ))}
    </div>
  );
}

export function WikipediaArticleSections({
  sections,
  headingLabel = 'Article Sections',
  defaultExpanded = false,
}: WikipediaArticleSectionsProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [allExpanded, setAllExpanded] = useState(defaultExpanded);

  const totalPanels = useMemo(() => countDisclosurePanels(sections), [sections]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container || !defaultExpanded) return;
    container.querySelectorAll('details').forEach((el) => {
      el.open = true;
    });
    setAllExpanded(true);
  }, [defaultExpanded]);

  const syncExpandedState = useCallback(() => {
    const container = containerRef.current;
    if (!container) return;
    const details = container.querySelectorAll('details');
    if (details.length === 0) {
      setAllExpanded(false);
      return;
    }
    const everyOpen = Array.from(details).every((el) => el.open);
    setAllExpanded(everyOpen);
  }, []);

  const handleToggleAll = useCallback(() => {
    const container = containerRef.current;
    if (!container) return;
    const nextOpen = !allExpanded;
    container.querySelectorAll('details').forEach((el) => {
      el.open = nextOpen;
    });
    setAllExpanded(nextOpen);
  }, [allExpanded]);

  if (sections.length === 0) {
    return null;
  }

  return (
    <div className="player-pane__wiki-sections" ref={containerRef}>
      <div className="player-pane__wiki-header">
        <span className="player-pane__wiki-label">
          {headingLabel} ({sections.length})
        </span>
        {totalPanels > 1 && (
          <button
            aria-expanded={allExpanded}
            className="player-pane__wiki-toggle-all"
            onClick={handleToggleAll}
            type="button"
          >
            {allExpanded ? 'Collapse all' : 'Expand all'}
          </button>
        )}
      </div>

      <div className="player-pane__wiki-list">
        {sections.map((section, index) => (
          <details
            className="player-pane__wiki-section"
            key={`${section.title}:${index}`}
            onToggle={syncExpandedState}
          >
            <summary className="player-pane__wiki-summary">
              <span className="player-pane__wiki-summary-title">{section.title}</span>
              {section.subsections.length > 0 && (
                <span className="player-pane__wiki-summary-meta">
                  {section.subsections.length}{' '}
                  {section.subsections.length === 1 ? 'subsection' : 'subsections'}
                </span>
              )}
            </summary>
            <div className="player-pane__wiki-section-body">
              <SectionParagraphs content={section.content} />
              {section.subsections.length > 0 && (
                <div className="player-pane__wiki-subsections">
                  {section.subsections.map((sub, subIndex) => (
                    <details
                      className="player-pane__wiki-section player-pane__wiki-section--nested"
                      key={`${sub.title}:${subIndex}`}
                      onToggle={syncExpandedState}
                    >
                      <summary className="player-pane__wiki-summary player-pane__wiki-summary--nested">
                        <span className="player-pane__wiki-summary-title">{sub.title}</span>
                      </summary>
                      <div className="player-pane__wiki-section-body player-pane__wiki-section-body--nested">
                        <SectionParagraphs content={sub.content} />
                        {sub.subsections.map((deep, deepIndex) => (
                          <DeepSectionBlocks
                            depth={0}
                            key={`${deep.title}:${deepIndex}`}
                            section={deep}
                          />
                        ))}
                      </div>
                    </details>
                  ))}
                </div>
              )}
            </div>
          </details>
        ))}
      </div>
    </div>
  );
}

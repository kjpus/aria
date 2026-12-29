import { useId, useState, type PropsWithChildren, type ReactNode } from 'react';
import { ChevronDownIcon } from './Icons';

type SectionCardProps = PropsWithChildren<{
  eyebrow?: string;
  title?: string;
  actions?: ReactNode;
  alignActions?: 'end' | 'inline';
  hideHeader?: boolean;
  collapsible?: boolean;
  collapsed?: boolean;
  defaultCollapsed?: boolean;
  onCollapsedChange?: (collapsed: boolean) => void;
}>;

export function SectionCard({
  eyebrow,
  title,
  actions,
  alignActions = 'end',
  hideHeader = false,
  collapsible = false,
  collapsed,
  defaultCollapsed = false,
  onCollapsedChange,
  children,
}: SectionCardProps) {
  const [internalCollapsed, setInternalCollapsed] = useState(defaultCollapsed);
  const bodyId = useId();
  const isCollapsible = collapsible && !hideHeader;
  const isCollapsed = isCollapsible
    ? (collapsed !== undefined ? collapsed : internalCollapsed)
    : false;

  function handleToggle() {
    if (!isCollapsible) {
      return;
    }
    const nextCollapsed = !isCollapsed;
    if (collapsed === undefined) {
      setInternalCollapsed(nextCollapsed);
    }
    onCollapsedChange?.(nextCollapsed);
  }

  return (
    <section
      className={`section-card${isCollapsible ? ' section-card--collapsible' : ''}${isCollapsed ? ' section-card--collapsed' : ''}`}
    >
      {!hideHeader ? (
        isCollapsible ? (
          <header
            className={`section-card__header section-card__header--collapsible${alignActions === 'inline' ? ' section-card__header--inline-actions' : ''}`}
          >
            <h2 className="section-card__heading">
              <button
                aria-controls={bodyId}
                aria-expanded={!isCollapsed}
                className="section-card__toggle"
                onClick={handleToggle}
                type="button"
              >
                <ChevronDownIcon className="section-card__chevron" size={16} />
                <span className="section-card__heading-text">
                  {eyebrow ? <span className="section-card__eyebrow">{eyebrow}</span> : null}
                  {title ? <span className="section-card__title">{title}</span> : null}
                </span>
              </button>
            </h2>
            {actions ? <div className="section-card__actions">{actions}</div> : null}
          </header>
        ) : (
          <header className="section-card__header">
            <div>
              {eyebrow ? <p className="section-card__eyebrow">{eyebrow}</p> : null}
              {title ? <h2>{title}</h2> : null}
            </div>
            {actions ? <div className="section-card__actions">{actions}</div> : null}
          </header>
        )
      ) : null}
      {isCollapsible ? (
        <div
          aria-hidden={isCollapsed}
          className="section-card__content"
          id={bodyId}
        >
          <div className="section-card__body">{children}</div>
        </div>
      ) : (
        <div className="section-card__body">{children}</div>
      )}
    </section>
  );
}

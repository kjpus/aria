import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';

export type ContextMenuPlacement = {
  x: number;
  y: number;
  maxHeight: number;
};

type ContextMenuProps = {
  anchorX: number;
  anchorY: number;
  onClose: () => void;
  children: ReactNode;
};

const VIEWPORT_PADDING = 12;
const MIN_MENU_HEIGHT = 120;
const ESTIMATED_MENU_WIDTH = 240;
const ESTIMATED_MENU_HEIGHT = 280;

export function resolveViewportContextMenuPlacement(
  anchorX: number,
  anchorY: number,
  menuWidth: number,
  menuHeight: number,
): ContextMenuPlacement {
  const viewportWidth = window.innerWidth;
  const viewportHeight = window.innerHeight;
  const playerBar = document.querySelector('.player-bar');
  const playerTop =
    playerBar instanceof HTMLElement
      ? playerBar.getBoundingClientRect().top
      : viewportHeight;

  const usableBottom =
    playerTop > VIEWPORT_PADDING + MIN_MENU_HEIGHT
      ? Math.min(viewportHeight, playerTop) - VIEWPORT_PADDING
      : viewportHeight - VIEWPORT_PADDING;
  const availableHeight = Math.max(MIN_MENU_HEIGHT, usableBottom - VIEWPORT_PADDING);
  const clampedHeight = Math.min(menuHeight, availableHeight);

  let top: number;
  if (anchorY + clampedHeight <= usableBottom) {
    top = Math.max(VIEWPORT_PADDING, anchorY);
  } else if (anchorY - clampedHeight >= VIEWPORT_PADDING) {
    top = anchorY - clampedHeight;
  } else {
    top = Math.max(VIEWPORT_PADDING, usableBottom - clampedHeight);
  }

  const maxHeight = Math.max(MIN_MENU_HEIGHT, usableBottom - top);

  const usableRight = viewportWidth - VIEWPORT_PADDING;
  let left: number;
  if (anchorX + menuWidth <= usableRight) {
    left = Math.max(VIEWPORT_PADDING, anchorX);
  } else if (anchorX - menuWidth >= VIEWPORT_PADDING) {
    left = anchorX - menuWidth;
  } else {
    left = Math.max(VIEWPORT_PADDING, usableRight - menuWidth);
  }

  return {
    x: Math.round(left),
    y: Math.round(top),
    maxHeight: Math.round(maxHeight),
  };
}

export function ContextMenu({
  anchorX,
  anchorY,
  onClose,
  children,
}: ContextMenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const [placement, setPlacement] = useState<ContextMenuPlacement>(() =>
    resolveViewportContextMenuPlacement(
      anchorX,
      anchorY,
      ESTIMATED_MENU_WIDTH,
      ESTIMATED_MENU_HEIGHT,
    ),
  );

  useLayoutEffect(() => {
    const menuEl = menuRef.current;
    if (!menuEl) {
      return;
    }

    const rect = menuEl.getBoundingClientRect();
    const borderY = Math.max(0, menuEl.offsetHeight - menuEl.clientHeight);
    const naturalWidth = Math.ceil(rect.width);
    const naturalHeight = Math.ceil(
      Math.max(rect.height, menuEl.scrollHeight + borderY),
    );
    const next = resolveViewportContextMenuPlacement(
      anchorX,
      anchorY,
      naturalWidth,
      naturalHeight,
    );

    setPlacement((current) =>
      current.x === next.x &&
      current.y === next.y &&
      current.maxHeight === next.maxHeight
        ? current
        : next,
    );
  }, [anchorX, anchorY, children]);

  useEffect(() => {
    const closeMenu = (event?: Event) => {
      if (
        event?.target instanceof Node &&
        menuRef.current?.contains(event.target)
      ) {
        if (event.type === 'pointerdown' || event.type === 'scroll') {
          return;
        }
      }

      if (event instanceof KeyboardEvent && event.key !== 'Escape') {
        return;
      }

      onCloseRef.current();
    };

    window.addEventListener('pointerdown', closeMenu);
    window.addEventListener('resize', closeMenu);
    window.addEventListener('keydown', closeMenu);
    window.addEventListener('scroll', closeMenu, true);

    return () => {
      window.removeEventListener('pointerdown', closeMenu);
      window.removeEventListener('resize', closeMenu);
      window.removeEventListener('keydown', closeMenu);
      window.removeEventListener('scroll', closeMenu, true);
    };
  }, []);

  return createPortal(
    <div
      className="album-context-menu"
      onContextMenu={(event) => {
        event.preventDefault();
        event.stopPropagation();
      }}
      ref={menuRef}
      role="menu"
      style={{
        left: `${placement.x}px`,
        top: `${placement.y}px`,
        maxHeight: `${placement.maxHeight}px`,
      }}
    >
      {children}
    </div>,
    document.body,
  );
}

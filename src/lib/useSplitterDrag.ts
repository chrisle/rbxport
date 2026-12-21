import { useCallback, useRef } from "react";

/**
 * A pointer drag on a splitter, reported as the size it asks for.
 *
 * `sign` is which way the pane grows: +1 when the handle is on the pane's
 * right or bottom edge, -1 when it is on the left or top, as the
 * sub-browser's outer one is.
 */
export function useSplitterDrag(size: number, sign: 1 | -1, onChange: (size: number) => void, axis: "x" | "y" = "x") {
  const from = useRef<{ at: number; size: number } | null>(null);
  const onPointerDown = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      from.current = { at: axis === "x" ? event.clientX : event.clientY, size };
      // Capture, so the drag survives the pointer leaving the handle.
      event.currentTarget.setPointerCapture(event.pointerId);
      event.preventDefault();
    },
    [size, axis],
  );
  const onPointerMove = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      const start = from.current;
      if (!start) return;
      onChange(start.size + sign * ((axis === "x" ? event.clientX : event.clientY) - start.at));
    },
    [onChange, sign, axis],
  );
  const onPointerUp = useCallback((event: React.PointerEvent<HTMLDivElement>) => {
    from.current = null;
    event.currentTarget.releasePointerCapture(event.pointerId);
  }, []);
  return { onPointerDown, onPointerMove, onPointerUp };
}

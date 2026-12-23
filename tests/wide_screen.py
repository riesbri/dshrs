"""A pyte screen that treats wide characters as real terminals do.

Overwriting the first half of a wide character blanks the other half in real
terminals, so Ratatui 0.30 no longer redraws that cell. pyte keeps an empty
stub there instead, and then fails to render the row.
"""
import pyte
from wcwidth import wcwidth


class Screen(pyte.Screen):
    @property
    def display(self):
        for y in range(self.lines):
            row = self.buffer[y]
            for x in range(self.columns):
                if row[x].data:
                    continue
                before = row[x - 1].data if x else ""
                if not before or wcwidth(before[0]) != 2:
                    row[x] = row[x]._replace(data=" ")
        return super().display

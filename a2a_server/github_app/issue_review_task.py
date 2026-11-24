"""Review verdict parsing retained for the Python Forgejo integration."""
import re
from typing import Any


def reviewer_verdict(review_task: dict[str, Any]) -> str | None:
    """Return the reviewer's terminal verdict when it can be parsed."""
    result = str(review_task.get('result') or '')
    upper_result = result.upper()

    verdict_matches = re.findall(
        r'(?:FINAL\s+(?:VERDICT|RESPONSE|STATUS)|VERDICT|STATUS)\s*:?\s*\**\s*'
        r'(APPROVED|CHANGES_REQUESTED|BLOCKED)\b',
        upper_result,
    )
    if verdict_matches:
        return verdict_matches[-1]

    line_verdicts = [
        match.group(1)
        for match in re.finditer(
            r'^\s*\**\s*(APPROVED|CHANGES_REQUESTED|BLOCKED)\b',
            upper_result,
            flags=re.MULTILINE,
        )
    ]
    if line_verdicts:
        return line_verdicts[-1]

    if 'CHANGES_REQUESTED' in upper_result:
        return 'CHANGES_REQUESTED'
    if re.search(r'\bBLOCKED\s*:', upper_result):
        return 'BLOCKED'
    if 'APPROVED' in upper_result:
        return 'APPROVED'
    return None

"""Regression tests for Windows planner open command, replan interrupts, and retry feedback."""

import asyncio

from ashborn.brain.prompt import system_prompt
from ashborn.decide.fake import FakeDecider
from ashborn.providers.base import ProviderError
from ashborn.types import Frame
from test_brain import _live
from test_unreadable_reply_retry import PARSE, Planner


def test_windows_app_client_prompt_advertises_open_without_cmd_copy():
    p = system_prompt(platform="windows", app_client=True)
    assert 'open "youtube in brave"' in p
    assert 'open "notepad"' in p
    assert "Prefer open over pressing win" in p
    assert "press cmd+v" not in p
    assert system_prompt(platform="windows", app_client=True, guide=True) == system_prompt(
        platform="windows", guide=True
    )


def test_replan_interrupt_skips_user_idle_wait_and_user_feedback():
    brain, _, _, _ = _live(
        "",
        decider=FakeDecider({"risk": 0, "step_done": 0.99}),
        max_turns=2,
        early_done_threshold=None,
    )
    brain.user_idle = lambda: 0.0  # would spin forever if treated as a user takeover
    brain.interrupt("needs_replan")
    assert brain._interrupted_by_replan is True
    # A real user event overrides the replan flag.
    brain.interrupt("user mouse_down")
    assert brain._interrupted_by_replan is False

    # Re-test clean needs_replan path through Brain.run.
    brain2, _, _, _ = _live(
        "",
        decider=FakeDecider({"risk": 0, "step_done": 0.99}),
        max_turns=1,
        early_done_threshold=None,
    )
    brain2.user_idle = lambda: 0.0
    brain2.provider = Planner('done "ok"\n')
    brain2.interrupt("needs_replan")
    result = asyncio.run(brain2.run("check screen"))
    assert result.status == "done"
    assert not any("The user interrupted" in f for f in brain2.feedback)


def test_unreadable_reply_retry_preserves_prior_feedback_and_zoom_images():
    brain, _, _, _ = _live(
        "",
        decider=FakeDecider({"risk": 0, "step_done": 0.99}),
        max_turns=1,
        early_done_threshold=None,
    )
    brain.provider = Planner(ProviderError(PARSE), 'done "ok"\n')
    brain.feedback.append("prior screen hint")
    zoom = Frame(jpeg=b"zoom", width=64, height=64, t=0.1, seq=9, label="top left")
    brain.extra_images.append(zoom)
    result = asyncio.run(brain.run("check zoom"))
    assert result.status == "done"
    assert len(brain.provider.calls) == 2
    retry_ctx = brain.provider.calls[1]["messages"][1].content
    assert "prior screen hint" in retry_ctx
    assert "could not be read by the model server" in retry_ctx

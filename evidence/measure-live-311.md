# Live session on vs off (#311)

Dev build of main at f77d93c, `SUGENTO_MCP=1`, temp data folders, scratch repo
`iiDon/sg-smoke-1796998376-8286`, Claude sonnet @ low, one worker card, prompt
"Reply with exactly the word OK. Use no tools." sent 10 times per setting.
Turns were sent by a temporary in-app driver that called the chat box's own send
(not committed), because the screen was locked and no real input was possible.
Time is send to first output (the app's metric from #226) and send to turn end.

| Setting | Median s to first output | Median s to turn end | Input tokens/turn (median / mean) | Output tokens/turn | Cache-read share | Failed |
| --- | --- | --- | --- | --- | --- | --- |
| live off | 2.26 | 5.57 | 32 / 2425 | 4 | 92.6% | 0 |
| live on | 1.02 | 1.61 | 32 / 2425 | 4 | 92.6% | 0 |

Input excludes cache reads, as the app counts it. The mean is high because turn 1
is cold (14693 input); later turns are about 32 in both settings.

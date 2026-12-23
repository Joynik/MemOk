"""Run real multilingual E5 retrieval in an isolated SQLite vault. First run downloads weights."""
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import time

CASES = [
    ("rail", "Поезд отправляется с Ленинградского вокзала в семь утра.", "Когда уходит электричка?"),
    ("backup", "Резервные копии документов хранятся на внешнем диске.", "Где найти бэкап файлов?"),
    ("food", "Для приготовления борща понадобятся свёкла, капуста и картофель.", "Какие овощи нужны для красного супа?"),
    ("pet", "Ветеринар назначил коту прививку в субботу.", "Когда везти кошку на вакцинацию?"),
    ("bike", "У велосипеда проколота задняя камера, нужно заклеить отверстие.", "Как починить спущенное колесо?"),
    ("books", "Библиотека закрыта по понедельникам.", "В какой день нельзя взять книгу напрокат?"),
    ("garden", "Рассаду томатов следует поливать тёплой водой вечером.", "Как ухаживать за молодыми помидорами?"),
    ("flight", "Авиакомпания разрешает взять в салон сумку весом до восьми килограммов.", "Какое ограничение массы ручной клади в самолёте?"),
]


EXTRA = [
    ("rail", "С какой станции начинается поездка по железной дороге?"),
    ("backup", "Куда сохраняются дубликаты данных на случай их потери?"),
    ("food", "Из чего сварить первое блюдо со свёклой?"),
    ("pet", "В какой день у питомца приём в ветклинике?"),
    ("bike", "Почему у двухколёсного транспорта спускает шина?"),
    ("books", "Когда выходной в читальном зале?"),
    ("garden", "В какое время суток увлажнять землю под томатами?"),
    ("flight", "Сколько килограммов багажа можно пронести на борт?"),
]


def run(binary):
    with tempfile.TemporaryDirectory() as tmp:
        vault = Path(tmp) / "notes"
        vault.mkdir()
        base = Path(tmp) / ".config/memok"
        base.mkdir(parents=True)
        (base / "config.toml").write_text(
            f'vaults=["{vault}"]\nauto_index=false\n[ollama]\nmodel="local:e5-small"\n'
            'url="http://127.0.0.1:1"\n[index]\nbackend="sqlite"\n')
        env = dict(os.environ, HOME=tmp)
        for name, fact, _ in CASES:
            (vault / f"{name}.md").write_text(f"- [fact] {fact}\n")
        subprocess.run([binary, "reindex"], env=env, check=True)
        with subprocess.Popen([binary, "run"], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True) as proc:
            errors = []
            try:
                seq = 0
                for tool in ("search_vault", "search_facts"):
                    for mode in ("semantic", "hybrid"):
                        elapsed = []
                        for name, query in [(n, q) for n, _, q in CASES] + EXTRA:
                            seq += 1
                            args = dict(query=query, mode=mode, limit=1)
                            start = time.perf_counter()
                            print(json.dumps(dict(jsonrpc="2.0", id=seq, method="tools/call",
                                                  params=dict(name=tool, arguments=args))),
                                  file=proc.stdin, flush=True)
                            result = json.loads(proc.stdout.readline())["result"]
                            elapsed.append(1000 * (time.perf_counter() - start))
                            assert not result.get("isError"), result
                            text = result["content"][0]["text"]
                            if f"{name}.md" not in text:
                                errors.append((tool, mode, query, text))
                        print(tool, mode, "median ms", round(median(elapsed), 1))
            finally:
                proc.stdin.close()
            print("Top 1", seq - len(errors), "/", seq)
            assert not errors, errors


if __name__ == "__main__":
    run(sys.argv[1])

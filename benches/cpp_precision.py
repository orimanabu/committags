"""Check hand-labelled C++ reference lines against pinned Git snapshots."""

import argparse
from pathlib import Path
import subprocess

ENVOY = "963edf19fbd4bd9db37700dfc8f01c1000e7168d"
MYSQL = "4573da3722ad8cb3395b032b06f990226dd2db4d"
BUCKET = "source/common/common/shared_token_bucket_impl.cc"
QUEUE = "source/common/coroutine/async_queue.h"
CONFIG = "source/common/config/xds_manager_impl.cc"

# Each row specifies the query, source file, required lines and forbidden lines.
CASES = {
    ENVOY: [
        ("Envoy::Network::ListenSocketImpl::setupSocket", "source/common/network/listen_socket_impl.h", [63, 86], []),
        ("Envoy::Thread::ThreadSynchronizer::syncPoint", BUCKET, [18, 25, 31, 42], []),
        ("Envoy::TokenBucketImpl::consume", BUCKET, [19, 26], []),
        ("Envoy::SharedTokenBucketImpl::consume", BUCKET, [], [19, 26]),
        ("Envoy::Config::SubscriptionFactoryImpl::subscriptionFromConfigSource", CONFIG, [311, 362], []),
        ("Envoy::Coroutine::AsyncQueue::Core::close", QUEUE, [331, 340, 383], []),
        ("Envoy::Coroutine::AsyncQueue::close", QUEUE, [], [331, 340, 383]),
        ("Envoy::Coroutine::AsyncQueue::Core::close", "source/common/network/listen_socket_impl.h", [], [45, 125]),
        ("Envoy::StringUtil::atoull", "source/server/server.cc", [700], []),
    ],
    MYSQL: [
        ("THD::set_db", "sql/parser_service.cc", [228, 231], []),
        ("THD::push_internal_handler", "sql/dd/impl/types/foreign_key_impl.cc", [115], []),
        ("THD::is_error", "sql/sql_parse.cc", [], [7380, 7385]),
    ],
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("envoy", type=Path)
    parser.add_argument("mysql", type=Path)
    args = parser.parse_args()
    tp = tn = fp = fn = 0
    for rev, repo in [(ENVOY, args.envoy), (MYSQL, args.mysql)]:
        results = {}
        for query, path, required, forbidden in CASES[rev]:
            if query not in results:
                outputs = []
                for options in ([], ["--zstd"]):
                    cmd = [args.binary.resolve(), *options, "ref", query, "--rev", rev]
                    outputs.append(set(subprocess.check_output(cmd, cwd=repo, text=True).splitlines()))
                if outputs[0] != outputs[1]:
                    raise RuntimeError(f"Index formats disagree for {query}")
                results[query] = outputs[0]
            for line in required + forbidden:
                key = f"{path}:{line}"
                hit = key in results[query]
                expected = line in required
                if hit != expected:
                    print("miss" if expected else "false positive", query, key)
                tp += hit and expected
                tn += not hit and not expected
                fp += hit and not expected
                fn += not hit and expected
    print(f"TP={tp} FN={fn} TN={tn} FP={fp}")


if __name__ == "__main__":
    main()
